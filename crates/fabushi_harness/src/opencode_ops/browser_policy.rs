#![forbid(unsafe_code)]

//! Thin workspace/preview/CDP policy adapter delegating URL, DOS-device, loopback, workspace-root,
//! bidi-control, and DevTools Protocol validation directly to the canonical `browser-policy` crate.

use super::{lexical_normalize_path, percent_decode};
use ::browser_policy::WorkspaceRootSafety;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Maximum characters preserved in a sanitized download filename.
pub const MAX_DOWNLOAD_FILENAME_CHARS: usize = 180;

/// Explicit allow-list of DevTools Protocol (`CDP`) methods permitted for confined browser tools.
/// Delegated directly to the canonical `browser-policy` crate so harness and engine never drift.
pub const ALLOWED_CDP_METHODS: &[&str] = ::browser_policy::ALLOWED_CDP_METHODS;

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
    #[error(
        "Refusal::GrantRequired: active BrowserGrant::Held is required before calling browser_* tools"
    )]
    GrantRequired,
    #[error("Refusal::CdpDisallowed:{0}")]
    CdpDisallowed(String),
}

/// Verified URL approved by [`BrowserPolicy::check_url`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllowedUrl {
    OcPreview { url: String, resolved_path: PathBuf },
    Https(String),
    LoopbackHttp(String),
}

/// Pure-Rust `#![forbid(unsafe_code)]` URL, workspace preview, symlink, DOS-device, CDP, and
/// download-name confinement policy backed by the canonical `browser-policy` crate.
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

    pub fn require_grant(&self, grant: &BrowserGrant) -> Result<(), Refusal> {
        match grant {
            BrowserGrant::Held { .. } => Ok(()),
            BrowserGrant::None | BrowserGrant::Revoked { .. } => Err(Refusal::GrantRequired),
        }
    }

    /// Validates a navigation or preview URL using canonical `browser_policy` primitives.
    pub fn check_url(&self, raw_url: &str) -> Result<AllowedUrl, Refusal> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(Refusal::Blocked("empty_url".to_string()));
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(Refusal::Blocked("control_char".to_string()));
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("%00") {
            return Err(Refusal::Workspace("encoded_separator_or_nul".to_string()));
        }
        let lower_before_query = trimmed
            .split(['?', '#'])
            .next()
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        if lower_before_query.contains("%2f") || lower_before_query.contains("%5c") {
            return Err(Refusal::Workspace("encoded_separator_or_nul".to_string()));
        }
        if ::browser_policy::is_file_scheme(trimmed) {
            return Err(Refusal::Blocked("raw_file_scheme".to_string()));
        }
        if ::browser_policy::extension_origin(trimmed) {
            return Err(Refusal::Blocked("extension_origin".to_string()));
        }
        if ::browser_policy::is_http_with_credentials(trimmed) {
            return Err(Refusal::Credentials);
        }

        let Some((scheme_raw, after_colon)) = trimmed.split_once(':') else {
            return Err(Refusal::Web("disallowed_scheme:none".to_string()));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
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

        let raw_path = raw_path_and_query.split(['?', '#']).next().unwrap_or("");
        let decoded_path = percent_decode(raw_path)
            .ok_or_else(|| Refusal::Blocked("malformed_percent_encoding".to_string()))?;
        if trimmed.contains('\\') || decoded_path.contains('\\') {
            return Err(Refusal::Workspace("backslash_forbidden".to_string()));
        }
        if decoded_path.contains('\0') {
            return Err(Refusal::Workspace("encoded_separator_or_nul".to_string()));
        }
        if decoded_path.split('/').any(|s| s == "..")
            || Path::new(&decoded_path)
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
                if extract_host(authority).is_empty() {
                    return Err(Refusal::Web("missing_host".to_string()));
                }
                Ok(AllowedUrl::Https(trimmed.to_string()))
            }
            "http" => {
                let host = extract_host(authority).to_ascii_lowercase();
                if self.allow_loopback_http
                    && (::browser_policy::is_strict_loopback_ip(&host) || host == "localhost")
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
        let home_str = self
            .home_dir
            .as_ref()
            .map(|h| lexical_normalize_path(h).to_string_lossy().into_owned());
        check_root_safety(&norm_root, home_str.as_deref(), self.home_dir.as_deref())?;

        let rel = decoded_path.trim_start_matches('/');
        let lex_resolved = lexical_normalize_path(&norm_root.join(rel));
        if lex_resolved != norm_root && !lex_resolved.starts_with(&norm_root) {
            return Err(Refusal::Workspace("escape".to_string()));
        }

        if let Ok(canon_root) = fs::canonicalize(&norm_root) {
            check_root_safety(&canon_root, home_str.as_deref(), self.home_dir.as_deref())?;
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

    pub fn is_cdp_method_allowed(method: &str) -> bool {
        ALLOWED_CDP_METHODS.contains(&method)
    }

    /// Validates a CDP command via [`ALLOWED_CDP_METHODS`] and canonical `browser_policy::check_cdp`.
    pub fn validate_cdp_command(&self, method: &str, params: &Value) -> Result<(), Refusal> {
        if !Self::is_cdp_method_allowed(method) {
            return Err(Refusal::CdpDisallowed(format!(
                "method '{method}' is not in ALLOWED_CDP_METHODS"
            )));
        }
        ::browser_policy::check_cdp(method, params, true).map_err(Refusal::CdpDisallowed)
    }

    pub fn sanitize_download_filename(raw_name: &str) -> String {
        sanitize_download_filename(raw_name)
    }
}

pub fn is_cdp_method_allowed(method: &str) -> bool {
    BrowserPolicy::is_cdp_method_allowed(method)
}

/// Sanitizes an untrusted download filename into a safe single-component filename,
/// delegating bidi-control and Windows DOS-device checks to `browser-policy`.
pub fn sanitize_download_filename(raw_name: &str) -> String {
    let leaf = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let mut cleaned: String = leaf
        .chars()
        .filter(|&ch| {
            !ch.is_control()
                && !::browser_policy::is_bidi_control(ch)
                && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    let trimmed = cleaned
        .trim_start_matches('.')
        .trim()
        .trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "download".to_string();
    }
    cleaned = trimmed.to_string();
    if detect_dos_device_segment(&cleaned).is_some() {
        cleaned.insert(0, '_');
    }
    if cleaned.chars().count() > MAX_DOWNLOAD_FILENAME_CHARS {
        cleaned = cleaned.chars().take(MAX_DOWNLOAD_FILENAME_CHARS).collect();
    }
    cleaned
}

/// Detects reserved Windows DOS device names by delegating to `browser_policy::is_windows_device_name`.
pub fn detect_dos_device_segment(path_str: &str) -> Option<String> {
    path_str
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .find(|seg| {
            let stem = seg.split('.').next().unwrap_or("").trim();
            ::browser_policy::is_windows_device_name(stem)
        })
        .map(ToString::to_string)
}

fn check_root_safety(
    root: &Path,
    home_str: Option<&str>,
    home_path: Option<&Path>,
) -> Result<(), Refusal> {
    let root_str = root.to_string_lossy();
    let trimmed = root_str.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Err(Refusal::BroadWorkspace);
    }
    match ::browser_policy::classify_workspace_root(trimmed, home_str) {
        WorkspaceRootSafety::Home => return Err(Refusal::HomeWorkspace),
        WorkspaceRootSafety::Broad => return Err(Refusal::BroadWorkspace),
        WorkspaceRootSafety::Safe | WorkspaceRootSafety::Invalid => {}
    }
    if let Some(home) = home_path {
        let norm_home = lexical_normalize_path(home);
        if root == norm_home
            || matches!(
                (fs::canonicalize(root), fs::canonicalize(&norm_home)),
                (Ok(r), Ok(h)) if r == h
            )
        {
            return Err(Refusal::HomeWorkspace);
        }
    }
    Ok(())
}

fn extract_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &authority[..=end + 1];
        }
    }
    authority.split(':').next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn allowed_cdp_methods_matches_canonical_browser_policy_with_zero_drift() {
        assert_eq!(ALLOWED_CDP_METHODS, ::browser_policy::ALLOWED_CDP_METHODS);
        let policy = BrowserPolicy::new("/tmp/fabushi-workspace", Some(PathBuf::from("/home/tester")));
        for method in ALLOWED_CDP_METHODS {
            assert!(BrowserPolicy::is_cdp_method_allowed(method));
            let params = if *method == "Page.setInterceptFileChooserDialog" {
                json!({ "enabled": true })
            } else {
                json!({})
            };
            assert!(
                policy.validate_cdp_command(method, &params).is_ok(),
                "expected allowed CDP method '{method}' to validate cleanly"
            );
        }
    }

    #[test]
    fn validate_cdp_command_enforces_strict_file_chooser_params_and_blocks_dangerous_methods() {
        let policy = BrowserPolicy::new("/tmp/fabushi-workspace", Some(PathBuf::from("/home/tester")));

        assert!(
            policy
                .validate_cdp_command("Page.setInterceptFileChooserDialog", &json!({ "enabled": false }))
                .is_ok()
        );
        for bad_params in [
            json!({}),
            json!({ "enabled": "true" }),
            json!({ "enabled": true, "cancel": true }),
            json!({ "enabled": true, "extra": 1 }),
            json!(true),
        ] {
            assert!(
                matches!(
                    policy.validate_cdp_command("Page.setInterceptFileChooserDialog", &bad_params),
                    Err(Refusal::CdpDisallowed(_))
                ),
                "expected rejection for params {bad_params}"
            );
        }

        for blocked in [
            "Network.getCookies",
            "Network.setCookies",
            "Network.setExtraHTTPHeaders",
            "Storage.getCookies",
            "DOM.setFileInputFiles",
            "Browser.close",
            "Extensions.loadUnpacked",
            "Page.navigate",
        ] {
            assert!(!BrowserPolicy::is_cdp_method_allowed(blocked));
            assert!(matches!(
                policy.validate_cdp_command(blocked, &json!({})),
                Err(Refusal::CdpDisallowed(_))
            ));
        }

        assert!(matches!(
            policy.validate_cdp_command("DOM.getDocument", &json!({ "pierce": true })),
            Err(Refusal::CdpDisallowed(_))
        ));
        assert!(matches!(
            policy.validate_cdp_command("Runtime.evaluate", &json!({ "userGesture": true })),
            Err(Refusal::CdpDisallowed(_))
        ));
    }

    #[test]
    fn encoded_slashes_allowed_in_https_query_strings_but_blocked_in_paths_and_nul_everywhere() {
        let policy = BrowserPolicy::new("/tmp/fabushi-workspace", Some(PathBuf::from("/home/tester")));
        assert!(
            policy
                .check_url("https://contribution.usercontent.google.com/download?token=abc%2Fdef%5Cghi&filename=project.zip")
                .is_ok(),
            "signed HTTPS query strings containing %2F/%5C must be permitted"
        );
        assert!(
            matches!(
                policy.check_url("https://example.com/a%2fb/file.zip"),
                Err(Refusal::Workspace(ref code)) if code == "encoded_separator_or_nul"
            ),
            "%2f in path component must remain rejected"
        );
        assert!(
            matches!(
                policy.check_url("https://example.com/a%5cb/file.zip"),
                Err(Refusal::Workspace(ref code)) if code == "encoded_separator_or_nul"
            ),
            "%5c in path component must remain rejected"
        );
        assert!(
            matches!(
                policy.check_url("https://example.com/download?token=abc%00def"),
                Err(Refusal::Workspace(ref code)) if code == "encoded_separator_or_nul"
            ),
            "%00 NUL byte must remain rejected even in query string"
        );
    }
}
