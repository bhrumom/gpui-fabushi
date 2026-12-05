#![forbid(unsafe_code)]

//! Pure-Rust `#![forbid(unsafe_code)]` [`BrowserPolicy`] confinement engine (`OC-F27`).
//!
//! Enforces strict workspace and web confinement for reverse desktop MCP `browser_*` tools:
//! - Unconditionally bans raw `file://` and UNC `file:////` URLs.
//! - Bans embedded credentials (`https://user:pass@host`).
//! - Bans `%2f`/`%5c`/`%00` encoded separators, backslashes, `..` (`ParentDir`) traversal, and
//!   physical symlink escapes outside the canonicalized workspace root.
//! - Bans Windows DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `COM¹`..`COM³`,
//!   `LPT1`..`LPT9`, `LPT¹`..`LPT³`) in any path segment.
//! - Bans `$HOME` (`Refusal::HomeWorkspace`) and overly broad roots like `/`
//!   (`Refusal::BroadWorkspace`) for `oc-preview://` scoped workspace previews.
//! - Enforces [`BrowserGrant::Held`] authorization before any agent `browser_*` tool executes.
//! - Enforces an explicit DevTools Protocol (`CDP`) allow-list and sanitizes download filenames.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Maximum characters preserved in a sanitized download filename.
pub const MAX_DOWNLOAD_FILENAME_CHARS: usize = 180;

/// Explicit allow-list of DevTools Protocol (`CDP`) methods permitted for confined browser tools.
pub const ALLOWED_CDP_METHODS: &[&str] = &[
    "Accessibility.getFullAXTree",
    "DOM.describeNode",
    "DOM.enable",
    "DOM.focus",
    "DOM.getBoxModel",
    "DOM.getContentQuads",
    "DOM.getDocument",
    "DOM.getFrameOwner",
    "DOM.querySelector",
    "DOM.querySelectorAll",
    "DOM.resolveNode",
    "DOM.scrollIntoViewIfNeeded",
    "Input.dispatchKeyEvent",
    "Input.dispatchMouseEvent",
    "Input.insertText",
    "Network.enable",
    "Network.getResponseBody",
    "Page.captureScreenshot",
    "Page.getFrameTree",
    "Page.getLayoutMetrics",
    "Page.handleJavaScriptDialog",
    "Runtime.callFunctionOn",
    "Runtime.evaluate",
    "Runtime.releaseObject",
];

const WINDOWS_DOS_DEVICES: &[&str] = &[
    "con",
    "prn",
    "aux",
    "nul",
    "com1",
    "com2",
    "com3",
    "com4",
    "com5",
    "com6",
    "com7",
    "com8",
    "com9",
    "lpt1",
    "lpt2",
    "lpt3",
    "lpt4",
    "lpt5",
    "lpt6",
    "lpt7",
    "lpt8",
    "lpt9",
    "com\u{00b9}",
    "com\u{00b2}",
    "com\u{00b3}",
    "lpt\u{00b9}",
    "lpt\u{00b2}",
    "lpt\u{00b3}",
];

/// Authorization state governing whether reverse MCP `browser_*` tools may execute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BrowserGrant {
    #[default]
    None,
    Held {
        grant_id: String,
        session_id: String,
        granted_at_ms: i64,
    },
    Revoked {
        reason: String,
    },
}

impl BrowserGrant {
    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held { .. })
    }
}

/// Structured refusal taxonomy returned by [`BrowserPolicy`].
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    #[error("Refusal::Credentials: URL must not contain embedded userinfo credentials")]
    Credentials,
    #[error("Refusal::Workspace:{0}")]
    Workspace(String),
    #[error("Refusal::HomeWorkspace: workspace preview root cannot be the user home directory")]
    HomeWorkspace,
    #[error("Refusal::BroadWorkspace: workspace preview root is too broad")]
    BroadWorkspace,
    #[error("Refusal::Blocked:{0}")]
    Blocked(String),
    #[error("Refusal::Web:{0}")]
    Web(String),
    #[error("Refusal::GrantRequired: active BrowserGrant::Held is required before calling browser_* tools")]
    GrantRequired,
    #[error("Refusal::CdpDisallowed:{0}")]
    CdpDisallowed(String),
}

/// Verified URL approved by [`BrowserPolicy::check_url`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllowedUrl {
    OcPreview {
        url: String,
        resolved_path: PathBuf,
    },
    Https(String),
    LoopbackHttp(String),
}

/// Pure-Rust `#![forbid(unsafe_code)]` URL, workspace preview, symlink, DOS-device, CDP, and
/// download-name confinement policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserPolicy {
    pub workspace_root: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub allow_loopback_http: bool,
}

impl BrowserPolicy {
    pub fn new(workspace_root: impl Into<PathBuf>, home_dir: Option<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            home_dir,
            allow_loopback_http: true,
        }
    }

    /// Verifies that an active [`BrowserGrant::Held`] is present before executing any `browser_*`
    /// reverse MCP tool.
    pub fn require_grant(&self, grant: &BrowserGrant) -> Result<(), Refusal> {
        match grant {
            BrowserGrant::Held { .. } => Ok(()),
            BrowserGrant::None | BrowserGrant::Revoked { .. } => Err(Refusal::GrantRequired),
        }
    }

    /// Validates a navigation or preview URL under strict [`BrowserPolicy`] confinement.
    pub fn check_url(&self, raw_url: &str) -> Result<AllowedUrl, Refusal> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(Refusal::Blocked("empty_url".to_string()));
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(Refusal::Blocked("control_char".to_string()));
        }

        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00") {
            return Err(Refusal::Workspace("encoded_separator_or_nul".to_string()));
        }

        let Some((scheme_raw, after_colon)) = trimmed.split_once(':') else {
            return Err(Refusal::Web("disallowed_scheme:none".to_string()));
        };
        let scheme = scheme_raw.to_ascii_lowercase();

        if scheme == "file" {
            return Err(Refusal::Blocked("raw_file_scheme".to_string()));
        }
        if matches!(
            scheme.as_str(),
            "chrome-extension"
                | "moz-extension"
                | "safari-web-extension"
                | "ms-browser-extension"
                | "extension"
        ) {
            return Err(Refusal::Blocked("extension_origin".to_string()));
        }

        let after_slashes = after_colon
            .strip_prefix("//")
            .ok_or_else(|| Refusal::Web(format!("disallowed_scheme:{scheme}")))?;

        let (authority, raw_path_and_query) = match after_slashes.find(['/', '?', '#']) {
            Some(idx) => (&after_slashes[..idx], &after_slashes[idx..]),
            None => (after_slashes, ""),
        };

        if authority.contains('@') {
            return Err(Refusal::Credentials);
        }

        let raw_path = raw_path_and_query
            .split(['?', '#'])
            .next()
            .unwrap_or("");
        let decoded_path = percent_decode(raw_path)
            .ok_or_else(|| Refusal::Blocked("malformed_percent_encoding".to_string()))?;

        if trimmed.contains('\\') || decoded_path.contains('\\') {
            return Err(Refusal::Workspace("backslash_forbidden".to_string()));
        }
        if decoded_path.contains('\0') {
            return Err(Refusal::Workspace("encoded_separator_or_nul".to_string()));
        }

        for seg in decoded_path.split('/').filter(|s| !s.is_empty()) {
            if seg == ".." {
                return Err(Refusal::Workspace("path_traversal".to_string()));
            }
        }
        if Path::new(&decoded_path)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(Refusal::Workspace("path_traversal".to_string()));
        }

        if let Some(dos_seg) = detect_dos_device_segment(&decoded_path) {
            return Err(Refusal::Blocked(format!("dos_device:{dos_seg}")));
        }

        match scheme.as_str() {
            "oc-preview" => self.check_oc_preview(trimmed, &decoded_path),
            "https" => {
                let host = extract_host(authority);
                if host.is_empty() {
                    return Err(Refusal::Web("missing_host".to_string()));
                }
                Ok(AllowedUrl::Https(trimmed.to_string()))
            }
            "http" => {
                let host = extract_host(authority).to_ascii_lowercase();
                if self.allow_loopback_http
                    && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]")
                {
                    Ok(AllowedUrl::LoopbackHttp(trimmed.to_string()))
                } else {
                    Err(Refusal::Web("insecure_http".to_string()))
                }
            }
            other => Err(Refusal::Web(format!("disallowed_scheme:{other}"))),
        }
    }

    fn check_oc_preview(&self, full_url: &str, decoded_path: &str) -> Result<AllowedUrl, Refusal> {
        let norm_root = lexical_normalize_path(&self.workspace_root);
        if is_broad_workspace_root(&norm_root) {
            return Err(Refusal::BroadWorkspace);
        }

        if let Some(ref home) = self.home_dir {
            let norm_home = lexical_normalize_path(home);
            if norm_root == norm_home {
                return Err(Refusal::HomeWorkspace);
            }
            if let (Ok(c_root), Ok(c_home)) = (fs::canonicalize(&norm_root), fs::canonicalize(&norm_home)) {
                if c_root == c_home {
                    return Err(Refusal::HomeWorkspace);
                }
            }
        }

        let rel = decoded_path.trim_start_matches('/');
        let joined = norm_root.join(rel);
        let lex_resolved = lexical_normalize_path(&joined);
        if lex_resolved != norm_root && !lex_resolved.starts_with(&norm_root) {
            return Err(Refusal::Workspace("escape".to_string()));
        }

        // Physical symlink confinement: if the workspace root exists on disk, canonicalize it and
        // verify the target (or its nearest existing ancestor) stays physically inside the root.
        if let Ok(canon_root) = fs::canonicalize(&norm_root) {
            if is_broad_workspace_root(&canon_root) {
                return Err(Refusal::BroadWorkspace);
            }
            if lex_resolved.exists() || lex_resolved.symlink_metadata().is_ok() {
                let canon_target = fs::canonicalize(&lex_resolved)
                    .map_err(|_| Refusal::Workspace("symlink_unresolvable".to_string()))?;
                if !canon_target.starts_with(&canon_root) {
                    return Err(Refusal::Workspace("symlink_escape".to_string()));
                }
                return Ok(AllowedUrl::OcPreview {
                    url: full_url.to_string(),
                    resolved_path: canon_target,
                });
            }
            // Check nearest existing ancestor for symlink escape even when the leaf does not yet exist.
            let mut probe = lex_resolved.clone();
            while let Some(parent) = probe.parent() {
                if parent.exists() || parent.symlink_metadata().is_ok() {
                    let canon_parent = fs::canonicalize(parent)
                        .map_err(|_| Refusal::Workspace("symlink_unresolvable".to_string()))?;
                    if !canon_parent.starts_with(&canon_root) {
                        return Err(Refusal::Workspace("symlink_escape".to_string()));
                    }
                    break;
                }
                probe = parent.to_path_buf();
            }
        }

        Ok(AllowedUrl::OcPreview {
            url: full_url.to_string(),
            resolved_path: lex_resolved,
        })
    }

    /// Returns whether a DevTools Protocol method is on the explicit [`ALLOWED_CDP_METHODS`] list.
    pub fn is_cdp_method_allowed(method: &str) -> bool {
        ALLOWED_CDP_METHODS.contains(&method)
    }

    /// Validates a DevTools Protocol (`CDP`) command name and parameters against the explicit
    /// allow-list and parameter guards.
    pub fn validate_cdp_command(&self, method: &str, params: &Value) -> Result<(), Refusal> {
        if !Self::is_cdp_method_allowed(method) {
            return Err(Refusal::CdpDisallowed(format!(
                "method '{method}' is not in ALLOWED_CDP_METHODS"
            )));
        }

        if matches!(method, "DOM.getDocument" | "DOM.describeNode")
            && params
                .get("pierce")
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        {
            return Err(Refusal::CdpDisallowed(format!(
                "'{method}' cannot pierce shadow roots or cross-origin frames"
            )));
        }

        if matches!(method, "Runtime.evaluate" | "Runtime.callFunctionOn") {
            for flag in [
                "includeCommandLineAPI",
                "userGesture",
                "allowUnsafeEvalBlockedByCSP",
            ] {
                if params
                    .get(flag)
                    .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
                {
                    return Err(Refusal::CdpDisallowed(format!(
                        "'{method}' forbids enabling '{flag}'"
                    )));
                }
            }
            for ctx_field in ["contextId", "executionContextId", "uniqueContextId"] {
                if params.get(ctx_field).is_some_and(|v| !v.is_null()) {
                    return Err(Refusal::CdpDisallowed(format!(
                        "'{method}' cannot target explicit '{ctx_field}'"
                    )));
                }
            }
        }

        if method == "DOM.resolveNode" {
            for ctx_field in ["contextId", "executionContextId", "uniqueContextId"] {
                if params.get(ctx_field).is_some_and(|v| !v.is_null()) {
                    return Err(Refusal::CdpDisallowed(format!(
                        "'DOM.resolveNode' cannot target explicit '{ctx_field}'"
                    )));
                }
            }
        }

        if method == "Input.dispatchMouseEvent" {
            if params
                .get("button")
                .and_then(Value::as_str)
                .is_some_and(|b| b.eq_ignore_ascii_case("middle"))
                || params
                    .get("buttons")
                    .and_then(Value::as_i64)
                    .is_some_and(|b| (b & 4) != 0)
            {
                return Err(Refusal::CdpDisallowed(
                    "'Input.dispatchMouseEvent' forbids middle-click paste".to_string(),
                ));
            }
        }

        Ok(())
    }

    /// Sanitizes an untrusted browser download filename by removing path separators, control/bidi
    /// characters, leading dots, and neutralizing Windows DOS device names (`CON`, `NUL`, `COM1`,
    /// `LPT³`, etc.).
    pub fn sanitize_download_filename(raw_name: &str) -> String {
        sanitize_download_filename(raw_name)
    }
}

/// Standalone helper for [`BrowserPolicy::is_cdp_method_allowed`].
pub fn is_cdp_method_allowed(method: &str) -> bool {
    BrowserPolicy::is_cdp_method_allowed(method)
}

/// Sanitizes an untrusted download filename into a safe single-component filename.
pub fn sanitize_download_filename(raw_name: &str) -> String {
    // Strip any path prefix on either Unix or Windows separators.
    let leaf = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();

    let mut cleaned: String = leaf
        .chars()
        .filter(|&ch| {
            !ch.is_control()
                && !is_bidi_control(ch)
                && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();

    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }
    cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();

    if cleaned.is_empty() {
        return "download".to_string();
    }

    if detect_dos_device_segment(&cleaned).is_some() {
        cleaned = format!("_{cleaned}");
    }

    if cleaned.chars().count() > MAX_DOWNLOAD_FILENAME_CHARS {
        cleaned = cleaned
            .chars()
            .take(MAX_DOWNLOAD_FILENAME_CHARS)
            .collect();
    }

    cleaned
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

/// Detects whether any path segment matches a reserved Windows DOS device name (`CON`, `PRN`,
/// `AUX`, `NUL`, `COM1`..`COM9`, `COM¹`..`COM³`, `LPT1`..`LPT9`, `LPT¹`..`LPT³`).
pub fn detect_dos_device_segment(path_str: &str) -> Option<String> {
    for raw_seg in path_str.replace('\\', "/").split('/') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        let stem = seg.split('.').next().unwrap_or("").trim().to_lowercase();
        if WINDOWS_DOS_DEVICES.contains(&stem.as_str()) {
            return Some(raw_seg.to_string());
        }
    }
    None
}

fn extract_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &authority[..=end + 1];
        }
    }
    authority.split(':').next().unwrap_or("")
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn is_broad_workspace_root(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "/" || trimmed == "." || trimmed == "\\" {
        return true;
    }
    // Reject bare Windows drive roots such as `C:\` or `C:/`.
    let bytes = trimmed.as_bytes();
    if bytes.len() <= 3 && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    false
}
