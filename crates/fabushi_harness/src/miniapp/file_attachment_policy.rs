//! Fail-closed path validation, secret-file denylist, MIME inference, and UTF-8 preview
//! helpers backing [`super::file_attachment`].

use std::fs;
use std::path::{Component, Path, PathBuf};

use super::file_attachment::WebMcpFileResolutionPolicy;

const BLOCKED_SYSTEM_PREFIXES: &[&str] = &[
    "/etc/shadow",
    "/etc/sudoers",
    "/etc/master.passwd",
    "/private/etc/shadow",
    "/private/etc/sudoers",
    "/private/etc/master.passwd",
    "/System",
    "/proc",
    "/sys",
    "/dev",
];

const SENSITIVE_ANCESTOR_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".password-store",
    "keychains",
];

const FABUSHI_SECRET_CHILDREN: &[&str] = &[
    "vault",
    "keyring",
    "secret",
    "secrets",
    "credential",
    "credentials",
    "token",
    "tokens",
    "auth",
];

/// Validates `raw_path` against UNC/device/autofs rules, symlinks, non-regular files,
/// restricted OS paths, explicit `denied_paths`, workspace containment, and the
/// unconditional secret-file denylist, returning the canonical regular file path.
pub(super) fn validate_and_canonicalize_host_file(
    raw_path: &str,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<PathBuf, String> {
    if raw_path.is_empty() || raw_path.chars().any(char::is_control) {
        return Err("Invalid WebMCP file_path: empty or contains control characters".to_string());
    }
    let slash_norm = raw_path.replace('\\', "/");
    if browser_policy::is_unc_or_device_path(raw_path)
        || browser_policy::is_unix_autofs_path(&slash_norm)
    {
        return Err(format!(
            "Blocked unsafe UNC/device/autofs path in WebMCP file_path: '{raw_path}'"
        ));
    }

    let expanded = expand_leading_tilde(raw_path);
    let is_relative = !expanded.is_absolute();
    let candidate = if is_relative {
        policy.workspace_root.join(&expanded)
    } else {
        expanded.clone()
    };

    if is_relative {
        let mut probe = policy.workspace_root.clone();
        for comp in expanded.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !policy.allow_external_paths {
                        return Err(format!(
                            "Refusing parent-directory traversal '..' in WebMCP file_path '{raw_path}'"
                        ));
                    }
                    probe.push(comp);
                }
                Component::Normal(seg) => {
                    probe.push(seg);
                    if let Ok(meta) = fs::symlink_metadata(&probe) {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "Refusing to traverse symlink component in WebMCP file_path '{raw_path}'"
                            ));
                        }
                    }
                }
                Component::RootDir | Component::Prefix(_) => {}
            }
        }
    }

    let leaf_meta = fs::symlink_metadata(&candidate)
        .map_err(|e| format!("Cannot access file '{raw_path}': {e}"))?;
    if leaf_meta.file_type().is_symlink() {
        return Err(format!("Refusing to attach symlink '{raw_path}' via WebMCP"));
    }
    if !leaf_meta.is_file() {
        return Err(format!("WebMCP file_path '{raw_path}' is not a regular file"));
    }

    let canon = fs::canonicalize(&candidate)
        .map_err(|e| format!("Cannot canonicalize WebMCP file_path '{raw_path}': {e}"))?;
    let canon_meta = fs::symlink_metadata(&canon)
        .map_err(|e| format!("Cannot inspect canonical file '{raw_path}': {e}"))?;
    if !canon_meta.is_file() {
        return Err(format!(
            "Canonical WebMCP file_path '{raw_path}' is not a regular file"
        ));
    }

    check_blocked_system_and_denied_paths(&canon, &candidate, &policy.denied_paths, raw_path)?;

    let canon_ws = fs::canonicalize(&policy.workspace_root)
        .unwrap_or_else(|_| normalize_lexical(&policy.workspace_root));
    let rel_in_workspace = canon.strip_prefix(&canon_ws).ok();
    if !policy.allow_external_paths && rel_in_workspace.is_none() {
        return Err(format!(
            "WebMCP file_path '{raw_path}' escapes allowed workspace root"
        ));
    }

    check_unconditional_secret_denylist(&canon, rel_in_workspace, raw_path)?;
    Ok(canon)
}

fn check_blocked_system_and_denied_paths(
    canon: &Path,
    candidate: &Path,
    denied_paths: &[PathBuf],
    raw_path: &str,
) -> Result<(), String> {
    let lex_cand = normalize_lexical(candidate);
    for blocked in BLOCKED_SYSTEM_PREFIXES {
        let bp = Path::new(blocked);
        let bp_canon = fs::canonicalize(bp).unwrap_or_else(|_| normalize_lexical(bp));
        if canon == bp_canon
            || canon.starts_with(&bp_canon)
            || canon == bp
            || canon.starts_with(bp)
            || lex_cand == bp
            || lex_cand.starts_with(bp)
        {
            return Err(format!(
                "Blocked restricted system path in WebMCP file_path: '{raw_path}'"
            ));
        }
    }
    for denied in denied_paths {
        let dp_canon = fs::canonicalize(denied).unwrap_or_else(|_| normalize_lexical(denied));
        let dp_lex = normalize_lexical(denied);
        if canon == dp_canon
            || canon.starts_with(&dp_canon)
            || canon == dp_lex
            || canon.starts_with(&dp_lex)
        {
            return Err(format!(
                "WebMCP file_path '{raw_path}' is inside an explicitly denied directory"
            ));
        }
    }
    Ok(())
}

fn check_unconditional_secret_denylist(
    canon: &Path,
    rel_in_workspace: Option<&Path>,
    raw_path: &str,
) -> Result<(), String> {
    if let Some(rel) = rel_in_workspace {
        let rel_str = rel.to_string_lossy();
        if browser_policy::preview::is_hidden_or_secret_path(&rel_str, cfg!(windows)) {
            return Err(format!(
                "Blocked hidden or secret file in WebMCP file_path: '{raw_path}'"
            ));
        }
    }

    if let Some(leaf) = canon.file_name().and_then(|n| n.to_str()) {
        let leaf_lower = leaf.to_ascii_lowercase();
        if browser_policy::preview::is_hidden_or_secret_path(leaf, cfg!(windows))
            || leaf_lower == ".env"
            || leaf_lower.starts_with(".env.")
            || leaf_lower.ends_with(".env")
            || leaf_lower.ends_with(".kdbx")
            || leaf_lower.ends_with(".keychain")
            || leaf_lower.ends_with(".keychain-db")
        {
            return Err(format!(
                "Blocked sensitive credential or hidden file in WebMCP file_path: '{raw_path}'"
            ));
        }
    }

    let comps: Vec<String> = canon
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    for (idx, seg) in comps.iter().enumerate() {
        if SENSITIVE_ANCESTOR_DIRS.contains(&seg.as_str()) {
            return Err(format!(
                "Blocked sensitive directory '{seg}' in WebMCP file_path: '{raw_path}'"
            ));
        }
        if matches!(seg.as_str(), ".fabushi" | ".openbot" | ".hermes") {
            if let Some(next) = comps.get(idx + 1) {
                if FABUSHI_SECRET_CHILDREN
                    .iter()
                    .any(|p| next == p || next.starts_with(p))
                {
                    return Err(format!(
                        "Blocked protected Fabushi secret store in WebMCP file_path: '{raw_path}'"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn expand_leading_tilde(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let mut pb = PathBuf::from(home);
            let rest = raw
                .strip_prefix("~/")
                .or_else(|| raw.strip_prefix("~\\"))
                .unwrap_or("");
            if !rest.is_empty() {
                pb.push(rest);
            }
            return pb;
        }
    }
    PathBuf::from(raw)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = stack.last() {
                    if matches!(last, Component::Normal(_)) {
                        stack.pop();
                        continue;
                    }
                    if matches!(last, Component::RootDir) {
                        continue;
                    }
                }
                stack.push(comp);
            }
            _ => stack.push(comp),
        }
    }
    stack.iter().collect()
}

pub(super) fn sanitize_webmcp_filename(raw: &str, fallback: &str) -> String {
    if raw.trim().is_empty() {
        return fallback.to_string();
    }
    let cleaned = browser_policy::sanitize_download_name(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn resolve_mime_type(file_name: &str, override_mime: Option<&str>) -> String {
    if let Some(raw_mime) = override_mime.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = browser_policy::sanitize_download_mime(raw_mime);
        if !clean.is_empty() && clean != "application/octet-stream" {
            return clean;
        }
    }
    let (ext_mime, _) = browser_policy::preview::mime_for_path(file_name);
    if ext_mime != "application/octet-stream" {
        return ext_mime.to_string();
    }
    match file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("zip") => "application/zip".to_string(),
        Some("m4a") => "audio/mp4".to_string(),
        Some("flac") => "audio/flac".to_string(),
        Some("rtf") => "application/rtf".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

pub(super) fn is_text_like_file(file_name: &str, mime_type: &str) -> bool {
    if mime_type.starts_with("text/")
        || matches!(
            mime_type,
            "application/json" | "application/xml" | "application/yaml"
        )
    {
        return true;
    }
    matches!(
        file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .as_deref(),
        Some("txt" | "md" | "markdown" | "json" | "csv" | "xml" | "yaml" | "yml" | "log")
    )
}

pub(super) fn cap_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub(super) fn extract_bounded_utf8_preview(bytes: &[u8], max_bytes: usize) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    if bytes.len() <= max_bytes {
        return std::str::from_utf8(bytes).ok().map(ToString::to_string);
    }
    let slice = &bytes[..max_bytes];
    for trim in 0..=3 {
        if let Ok(valid) = std::str::from_utf8(&slice[..slice.len().saturating_sub(trim)]) {
            return Some(valid.to_string());
        }
    }
    None
}
