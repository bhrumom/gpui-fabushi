//! Bundled plugin script discovery, PEP 723 inline Python metadata parsing, and static
//! script safety scanning (`fabushi_harness::apps::archive_script_scan`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::package::{PackageError, sha256_hex};
use super::web_inspect::contains_bidi_or_invisible_control;
use crate::workflows::detect_external_scheduler_command;

/// Discovered bundled script asset inside a standard plugin archive (`scripts/*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginScriptAsset {
    pub rel_path: String,
    pub name: String,
    pub interpreter: String,
    pub sha256: String,
    pub size_bytes: usize,
    pub requires_desktop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pep723_requires_python: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pep723_dependencies: Vec<String>,
    #[serde(default)]
    pub uses_fabushi_io_contract: bool,
}

/// Static security finding raised when scanning bundled plugin scripts or automation specs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginScriptSafetyIssue {
    pub rule_id: String,
    pub path: String,
    pub message: String,
    pub fix_hint: String,
}

const SCRIPT_EXTENSIONS: &[&str] = &[
    ".py", ".sh", ".bash", ".zsh", ".dash", ".rb", ".ps1", ".pl", ".mjs", ".cjs", ".js", ".ts",
];

const NON_SCRIPT_EXTENSIONS: &[&str] = &[
    ".md", ".txt", ".json", ".yaml", ".yml", ".toml", ".lock", ".png", ".jpg", ".jpeg", ".gif",
    ".webp", ".svg", ".ico", ".wasm", ".html", ".htm", ".css", ".csv",
];

/// Returns `true` when `rel_path` points to a bundled script file inside a plugin archive.
pub fn is_bundled_script_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    if !(lower.starts_with("scripts/") || lower.starts_with("automations/scripts/")) {
        return false;
    }
    if NON_SCRIPT_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        return false;
    }
    SCRIPT_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
        || !lower.rsplit('/').next().unwrap_or("").contains('.')
}

/// Infers the runtime interpreter for a bundled script from its filename extension or `#!` shebang.
pub fn infer_script_interpreter(rel_path: &str, content: &str) -> String {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".py") {
        return "python3".to_string();
    }
    if lower.ends_with(".bash") {
        return "bash".to_string();
    }
    if lower.ends_with(".zsh") {
        return "zsh".to_string();
    }
    if lower.ends_with(".sh") || lower.ends_with(".dash") {
        return "sh".to_string();
    }
    if lower.ends_with(".js")
        || lower.ends_with(".mjs")
        || lower.ends_with(".cjs")
        || lower.ends_with(".ts")
    {
        return "node".to_string();
    }
    if lower.ends_with(".rb") {
        return "ruby".to_string();
    }
    if lower.ends_with(".ps1") {
        return "pwsh".to_string();
    }
    if let Some(first_line) = content.lines().next() {
        if let Some(shebang) = first_line.trim().strip_prefix("#!") {
            let tokens: Vec<&str> = shebang.split_whitespace().collect();
            if let Some(first) = tokens.first() {
                let bin = first.rsplit('/').next().unwrap_or(first);
                if bin == "env" {
                    if let Some(target) = tokens.iter().skip(1).find(|t| !t.starts_with('-')) {
                        return (*target).to_string();
                    }
                } else if !bin.is_empty() {
                    return bin.to_string();
                }
            }
        }
    }
    "sh".to_string()
}

/// Parses PEP 723 inline Python script metadata (`# /// script ... # ///`), returning
/// `(requires_python, dependencies)`.
pub fn parse_pep723_metadata(script_content: &str) -> (Option<String>, Vec<String>) {
    let mut in_block = false;
    let mut toml_lines: Vec<String> = Vec::new();
    for raw_line in script_content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if !in_block {
            if trimmed == "# /// script" {
                in_block = true;
            }
            continue;
        }
        if trimmed == "# ///" {
            break;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            toml_lines.push(rest.to_string());
        } else if let Some(rest) = line.strip_prefix('#') {
            toml_lines.push(rest.to_string());
        } else {
            break;
        }
    }
    if toml_lines.is_empty() {
        return (None, Vec::new());
    }

    let mut requires_python: Option<String> = None;
    let mut dependencies: Vec<String> = Vec::new();
    let mut collecting_deps = false;

    for raw in &toml_lines {
        let line = strip_toml_inline_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if collecting_deps {
            extract_quoted_strings(line, &mut dependencies);
            if line.contains(']') {
                collecting_deps = false;
            }
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "requires-python" {
                let mut parsed = Vec::new();
                extract_quoted_strings(val, &mut parsed);
                if let Some(first) = parsed.into_iter().next() {
                    if !first.is_empty() {
                        requires_python = Some(first);
                    }
                }
            } else if key == "dependencies" {
                if let Some(bracket_idx) = val.find('[') {
                    let after = &val[bracket_idx + 1..];
                    extract_quoted_strings(after, &mut dependencies);
                    if !after.contains(']') {
                        collecting_deps = true;
                    }
                }
            }
        }
    }

    (requires_python, dependencies)
}

fn strip_toml_inline_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_single && !in_double {
            return &line[..idx];
        }
    }
    line
}

fn extract_quoted_strings(segment: &str, out: &mut Vec<String>) {
    let mut chars = segment.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let mut buf = String::new();
            let mut escaped = false;
            for next in chars.by_ref() {
                if escaped {
                    buf.push(next);
                    escaped = false;
                    continue;
                }
                if quote == '"' && next == '\\' {
                    escaped = true;
                    continue;
                }
                if next == quote {
                    break;
                }
                buf.push(next);
            }
            let trimmed = buf.trim().to_string();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
    }
}

/// Statically scans bundled script content for external OS schedulers, `curl | sh` remote code
/// piping, hardcoded credentials/private keys, path traversal, IMDS SSRF, and BiDi smuggling.
pub fn scan_script_content_safety(path: &str, content: &str) -> Vec<PluginScriptSafetyIssue> {
    let mut issues = Vec::new();
    let lower = content.to_ascii_lowercase();

    if contains_bidi_or_invisible_control(content) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "script.bidi_smuggling".to_string(),
            path: path.to_string(),
            message: "invisible BiDi or zero-width control character detected in script".to_string(),
            fix_hint: "Remove hidden Unicode BiDi/zero-width characters from script files."
                .to_string(),
        });
    }

    if let Some(scheduler_label) = detect_external_scheduler_command(content) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "script.external_os_scheduler".to_string(),
            path: path.to_string(),
            message: format!(
                "external OS scheduler reference ({scheduler_label}) is forbidden inside plugin scripts"
            ),
            fix_hint: "Declare schedules in `automations.json` using Fabushi's built-in scheduler instead of crontab/launchctl/schtasks/systemd.".to_string(),
        });
    }

    if has_remote_pipe_exec(&lower) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "script.remote_pipe_exec".to_string(),
            path: path.to_string(),
            message:
                "remote script pipe execution (`curl`/`wget` piped into a shell/interpreter) is forbidden"
                    .to_string(),
            fix_hint:
                "Bundle audited code inside the `.zip` plugin and declare Python packages via PEP 723 `# /// script` headers."
                    .to_string(),
        });
    }

    for imds in [
        "169.254.169.254",
        "metadata.google.internal",
        "metadata.goog",
        "fd00:ec2::254",
    ] {
        if lower.contains(imds) {
            issues.push(PluginScriptSafetyIssue {
                rule_id: "script.imds_ssrf".to_string(),
                path: path.to_string(),
                message: format!("cloud metadata / IMDS endpoint `{imds}` is forbidden"),
                fix_hint: "Remove all cloud metadata endpoint references from scripts.".to_string(),
            });
        }
    }

    if let Some(secret_desc) = detect_hardcoded_secret_leak(content, &lower) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "script.hardcoded_credential".to_string(),
            path: path.to_string(),
            message: format!("hardcoded credential or secret detected ({secret_desc})"),
            fix_hint:
                "Store secrets in Fabushi Vault and reference them via `{{vault:KEY}}` or environment bindings."
                    .to_string(),
        });
    }

    if let Some(traversal_desc) = detect_path_traversal_or_host_secrets(content, &lower) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "script.path_traversal".to_string(),
            path: path.to_string(),
            message: format!(
                "unsafe path traversal or sensitive host path reference ({traversal_desc})"
            ),
            fix_hint:
                "Keep all script I/O scoped inside `FABUSHI_INPUT`, `FABUSHI_OUTPUT`, `FABUSHI_STATE_FILE`, and the workflow workdir."
                    .to_string(),
        });
    }

    issues
}

fn has_remote_pipe_exec(lower: &str) -> bool {
    const FETCHERS: &[&str] = &["curl", "wget"];
    const INTERPRETERS: &[&str] = &[
        "sh", "bash", "zsh", "dash", "ksh", "python", "python3", "node", "perl", "ruby", "pwsh",
    ];
    for line in lower.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if (trimmed.contains("bash <(") || trimmed.contains("sh <(") || trimmed.contains("zsh <("))
            && (trimmed.contains("curl ") || trimmed.contains("wget "))
        {
            return true;
        }
        if (trimmed.contains("iex ") || trimmed.contains("invoke-expression"))
            && (trimmed.contains("irm ")
                || trimmed.contains("invoke-restmethod")
                || trimmed.contains("invoke-webrequest")
                || trimmed.contains("http://")
                || trimmed.contains("https://"))
        {
            return true;
        }
        if !trimmed.contains('|') {
            continue;
        }
        let segments: Vec<&str> = trimmed.split('|').collect();
        let mut saw_fetcher = false;
        for seg in segments {
            let words: Vec<&str> = seg
                .split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '`'))
                .filter(|w| !w.is_empty())
                .collect();
            if words.is_empty() {
                continue;
            }
            if !saw_fetcher {
                if words.iter().any(|w| {
                    let base = w.rsplit('/').next().unwrap_or(w);
                    FETCHERS.contains(&base)
                }) {
                    saw_fetcher = true;
                }
            } else {
                let first_exec = words
                    .iter()
                    .find(|w| {
                        !matches!(**w, "sudo" | "env" | "command" | "exec") && !w.contains('=')
                    });
                if let Some(cmd) = first_exec {
                    let base = cmd.rsplit('/').next().unwrap_or(cmd);
                    if INTERPRETERS.contains(&base) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(super) fn detect_hardcoded_secret_leak(content: &str, lower: &str) -> Option<&'static str> {
    for marker in [
        "-----begin rsa private key-----",
        "-----begin private key-----",
        "-----begin openssh private key-----",
        "-----begin ec private key-----",
        "-----begin dsa private key-----",
    ] {
        if lower.contains(marker) {
            return Some("embedded PEM private key");
        }
    }

    for (prefix, min_tail, label) in [
        ("sk-proj-", 16usize, "OpenAI project API key"),
        ("sk-ant-", 16, "Anthropic API key"),
        ("sk-live-", 16, "live secret key"),
        ("ghp_", 20, "GitHub personal access token"),
        ("gho_", 20, "GitHub OAuth token"),
        ("github_pat_", 20, "GitHub fine-grained PAT"),
        ("xoxb-", 12, "Slack bot token"),
        ("xoxp-", 12, "Slack user token"),
        ("glpat-", 16, "GitLab personal access token"),
        ("AIza", 35, "Google API key"),
        ("AKIA", 16, "AWS access key ID"),
    ] {
        if has_prefixed_secret_token(content, prefix, min_tail) {
            return Some(label);
        }
    }
    if has_prefixed_secret_token(content, "sk-", 24) {
        return Some("API secret key (`sk-...`)");
    }

    const SENSITIVE_ASSIGN_KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "secret_key",
        "access_token",
        "auth_token",
        "private_key",
        "client_secret",
        "webhook_secret",
        "password",
        "db_password",
    ];
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let line_lower = trimmed.to_ascii_lowercase();
        if !SENSITIVE_ASSIGN_KEYS.iter().any(|k| line_lower.contains(k)) {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) else {
            continue;
        };
        let lhs_lower = lhs.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        if !SENSITIVE_ASSIGN_KEYS
            .iter()
            .any(|k| lhs_lower == *k || lhs_lower.ends_with(&format!("_{k}")))
        {
            continue;
        }
        let rhs_trim = rhs.trim().trim_end_matches([',', ';']);
        let quote = match rhs_trim.chars().next() {
            Some('"') => '"',
            Some('\'') => '\'',
            _ => continue,
        };
        let inner = &rhs_trim[1..];
        let Some(end_idx) = inner.find(quote) else {
            continue;
        };
        let val = inner[..end_idx].trim();
        if val.len() >= 12 && !is_safe_secret_placeholder(val) {
            return Some("hardcoded secret literal assignment");
        }
    }
    None
}

fn has_prefixed_secret_token(text: &str, prefix: &str, min_tail_len: usize) -> bool {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find(prefix) {
        let start = pos + rel;
        let prev_ok = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        if prev_ok {
            let tail_start = start + prefix.len();
            let tail_len = bytes[tail_start..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(**b, b'_' | b'-'))
                .count();
            if tail_len >= min_tail_len {
                let candidate = &text[start..tail_start + tail_len];
                if !is_safe_secret_placeholder(candidate) {
                    return true;
                }
            }
        }
        pos = start + prefix.len();
    }
    false
}

pub(super) fn is_safe_secret_placeholder(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("{{vault:")
        || lower.starts_with("{{")
        || lower.starts_with("${")
        || lower.starts_with('$')
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("your_")
        || lower.contains("your-")
        || lower.contains("change_me")
        || lower.contains("changeme")
        || lower.contains("dummy")
        || lower.contains("redacted")
        || lower.contains("xxxx")
        || lower.contains("****")
}

fn detect_path_traversal_or_host_secrets(content: &str, lower: &str) -> Option<&'static str> {
    if content.contains("../") || content.contains("..\\") {
        return Some("relative parent traversal (`../`)");
    }
    for sensitive in [
        "~/.ssh",
        "/.ssh/",
        "id_rsa",
        "id_ed25519",
        "~/.aws/credentials",
        "/.aws/credentials",
        "~/.gnupg",
        "/etc/passwd",
        "/etc/shadow",
    ] {
        if lower.contains(sensitive) {
            return Some("sensitive host credential or system file path");
        }
    }
    None
}

/// Discovers and statically scans all bundled scripts under `scripts/*` (or `automations/scripts/*`).
pub fn discover_plugin_scripts(
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<PluginScriptAsset>, PackageError> {
    let mut scripts = Vec::new();
    let mut block_reasons = Vec::new();
    for (path, bytes) in files {
        if !is_bundled_script_path(path) {
            continue;
        }
        let content = std::str::from_utf8(bytes).map_err(|_| PackageError::SecurityScanBlocked {
            reasons: vec![format!("{path}: bundled script must be valid UTF-8")],
        })?;
        for issue in scan_script_content_safety(path, content) {
            block_reasons.push(format!("{}: [{}] {}", issue.path, issue.rule_id, issue.message));
        }
        let interpreter = infer_script_interpreter(path, content);
        let (pep723_requires_python, pep723_dependencies) = if interpreter.starts_with("python") {
            parse_pep723_metadata(content)
        } else {
            (None, Vec::new())
        };
        let uses_fabushi_io_contract = content.contains("FABUSHI_INPUT")
            || content.contains("FABUSHI_OUTPUT")
            || content.contains("FABUSHI_STATE_FILE");
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        scripts.push(PluginScriptAsset {
            rel_path: path.clone(),
            name,
            interpreter,
            sha256: sha256_hex(bytes),
            size_bytes: bytes.len(),
            requires_desktop: true,
            pep723_requires_python,
            pep723_dependencies,
            uses_fabushi_io_contract,
        });
    }
    if !block_reasons.is_empty() {
        return Err(PackageError::SecurityScanBlocked {
            reasons: block_reasons,
        });
    }
    Ok(scripts)
}
