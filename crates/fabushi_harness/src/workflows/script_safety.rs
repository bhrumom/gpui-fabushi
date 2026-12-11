//! Static script safety scanner shared by `workflows::validator` and `apps::preflight_scan`.
//!
//! Blocks:
//! - External OS schedulers (`launchctl`, `LaunchAgents`, `crontab`, `schtasks`, `systemd`)
//! - Remote pipe-to-shell execution (`curl ... | sh`, `wget ... | bash`, `iwr ... | iex`)
//! - Hardcoded high-entropy credential/token literals (where Fabushi Vault secrets must be used)
//! - Path traversal (`../`, `..\`, sensitive host credential files like `~/.ssh/id_*`, `/etc/shadow`)

use serde::{Deserialize, Serialize};

/// Category of static security finding raised against a workflow or plugin script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptSafetyKind {
    ExternalOsScheduler,
    RemotePipeToShell,
    HardcodedSecretLiteral,
    PathTraversal,
}

/// Actionable static safety finding returned by [`scan_script_safety`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptSafetyFinding {
    pub kind: ScriptSafetyKind,
    pub code: String,
    pub message: String,
    pub hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// Patterns forbidden inside workflow scripts/commands because they install external OS timers
/// outside Fabushi's internal `FabushiScheduler`.
const EXTERNAL_SCHEDULER_PATTERNS: &[(&str, &str)] = &[
    ("launchctl", "macOS launchctl"),
    ("launchagents", "macOS LaunchAgents plist"),
    ("launchdaemons", "macOS LaunchDaemons plist"),
    ("crontab", "Unix crontab"),
    ("/etc/cron", "system /etc/cron directory"),
    ("/var/spool/cron", "system cron spool"),
    ("schtasks", "Windows schtasks"),
    ("register-scheduledtask", "Windows PowerShell ScheduledTask"),
    ("systemd-run", "Linux systemd-run timer"),
    ("systemctl enable", "Linux systemd unit enablement"),
    ("/etc/systemd/system", "Linux system systemd unit path"),
    (".config/systemd/user", "Linux user systemd unit path"),
];

pub(crate) const INTERNAL_SCHEDULE_HINT: &str = "Use Fabushi's built-in internal `schedule` field (e.g. `Cron { expression: \"0 9 1 * *\", timezone: Some(\"Asia/Shanghai\") }`) instead of installing external OS timers.";

const PIPE_SHELL_HINT: &str = "Never pipe remote URLs directly into an interpreter (`curl | sh`); bundle deterministic pinned scripts or declare PEP 723 dependencies instead.";

const VAULT_SECRET_HINT: &str = "Store credentials in Fabushi OS Keyring Vault and inject them via `{{ $secrets.<key> }}` or Vault-bound environment variables instead of hardcoding literals.";

const PATH_TRAVERSAL_HINT: &str = "Keep all file reads/writes inside `FABUSHI_WORKFLOW_WORKDIR` or `FABUSHI_STATE_FILE`/`FABUSHI_OUTPUT` without `..` traversal or host credential paths.";

/// Checks arbitrary script text or command arguments for external OS scheduler commands.
pub fn detect_external_scheduler_command(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for &(needle, label) in EXTERNAL_SCHEDULER_PATTERNS {
        if lower.contains(needle) {
            return Some(label);
        }
    }
    None
}

/// Returns `true` if a filesystem path or CLI argument contains parent-directory traversal (`..`)
/// or targets sensitive host credential stores.
pub fn has_path_traversal(path_or_arg: &str) -> bool {
    let trimmed = path_or_arg.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == ".."
        || trimmed.starts_with("../")
        || trimmed.starts_with("..\\")
        || trimmed.ends_with("/..")
        || trimmed.ends_with("\\..")
        || trimmed.contains("/../")
        || trimmed.contains("\\..\\")
        || trimmed.contains("/..\\")
        || trimmed.contains("\\../")
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    SENSITIVE_HOST_PATHS.iter().any(|pat| lower.contains(pat))
}

const SENSITIVE_HOST_PATHS: &[&str] = &[
    "/etc/shadow",
    "/etc/sudoers",
    "/.ssh/id_",
    "/.ssh/authorized_keys",
    "/.aws/credentials",
    "/.kube/config",
    "/.gnupg/",
    "/.netrc",
];

/// Scans arbitrary script source text for forbidden external schedulers, remote pipe-to-shell
/// execution, hardcoded secret/token literals, and path traversal attempts.
pub fn scan_script_safety(source: &str) -> Vec<ScriptSafetyFinding> {
    let mut findings = Vec::new();

    // Multi-line check for pipe-to-shell across backslash line continuations.
    let collapsed = source.replace("\\\r\n", " ").replace("\\\n", " ");
    for (idx, line) in collapsed.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_comment = is_pure_comment_line(trimmed);

        if !is_comment {
            if let Some(sched) = detect_external_scheduler_command(trimmed) {
                findings.push(ScriptSafetyFinding {
                    kind: ScriptSafetyKind::ExternalOsScheduler,
                    code: "external_os_scheduler_forbidden".to_string(),
                    message: format!(
                        "external OS scheduler reference ({sched}) is forbidden inside Fabushi scripts"
                    ),
                    hint: INTERNAL_SCHEDULE_HINT.to_string(),
                    line: Some(line_no),
                });
            }

            if detect_remote_pipe_to_shell(trimmed) {
                findings.push(ScriptSafetyFinding {
                    kind: ScriptSafetyKind::RemotePipeToShell,
                    code: "remote_pipe_to_shell_forbidden".to_string(),
                    message: "piping remote network downloads directly into a shell/interpreter (`curl | sh`) is forbidden".to_string(),
                    hint: PIPE_SHELL_HINT.to_string(),
                    line: Some(line_no),
                });
            }

            if let Some(traversal_detail) = detect_script_path_traversal(trimmed) {
                findings.push(ScriptSafetyFinding {
                    kind: ScriptSafetyKind::PathTraversal,
                    code: "path_traversal_forbidden".to_string(),
                    message: format!("path traversal or sensitive host path access detected ({traversal_detail})"),
                    hint: PATH_TRAVERSAL_HINT.to_string(),
                    line: Some(line_no),
                });
            }
        }

        // Check hardcoded credentials even inside comments/assignments (except PEP 723 header lines).
        if !trimmed.starts_with("# ///") {
            if let Some(secret_kind) = detect_hardcoded_secret_literal(trimmed) {
                findings.push(ScriptSafetyFinding {
                    kind: ScriptSafetyKind::HardcodedSecretLiteral,
                    code: "hardcoded_secret_literal".to_string(),
                    message: format!(
                        "hardcoded credential or high-entropy secret literal detected ({secret_kind})"
                    ),
                    hint: VAULT_SECRET_HINT.to_string(),
                    line: Some(line_no),
                });
            }
        }
    }

    findings
}

fn is_pure_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with('#') || trimmed.starts_with("//")
}

/// Detects `curl`/`wget`/`iwr`/`invoke-webrequest` piped into a shell or script interpreter.
pub fn detect_remote_pipe_to_shell(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if let Some((lhs, rhs)) = lower.split_once('|') {
        let downloads_remote = lhs.contains("curl ")
            || lhs.starts_with("curl\t")
            || lhs.contains("wget ")
            || lhs.starts_with("wget\t")
            || lhs.contains("invoke-webrequest")
            || lhs.contains("iwr ")
            || lhs.contains("fetch ");
        if downloads_remote {
            let rhs_tokens: Vec<&str> = rhs
                .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '(' | ')'))
                .filter(|t| !t.is_empty())
                .collect();
            let target_cmd = rhs_tokens
                .iter()
                .find(|t| !matches!(**t, "sudo" | "env" | "command" | "nohup"))
                .copied()
                .unwrap_or("");
            let cmd_base = target_cmd.rsplit('/').next().unwrap_or(target_cmd);
            if matches!(
                cmd_base,
                "sh" | "bash"
                    | "zsh"
                    | "dash"
                    | "ash"
                    | "ksh"
                    | "fish"
                    | "python"
                    | "python3"
                    | "perl"
                    | "ruby"
                    | "node"
                    | "eval"
                    | "iex"
                    | "invoke-expression"
                    | "pwsh"
                    | "powershell"
            ) {
                return true;
            }
        }
    }
    // Also detect `bash <(curl ...)` / `sh <(wget ...)` process substitution.
    (lower.contains("bash <(") || lower.contains("sh <(") || lower.contains("zsh <("))
        && (lower.contains("curl ") || lower.contains("wget "))
}

fn detect_script_path_traversal(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    for &pat in SENSITIVE_HOST_PATHS {
        if lower.contains(pat) {
            return Some(pat);
        }
    }
    if line.contains("../") || line.contains("..\\") {
        // Ignore harmless URL schemes without traversal only if every occurrence is clearly not a path.
        // In practice, `../` or `..\` in automation scripts is unsafe traversal and should be avoided.
        return Some("../");
    }
    None
}

const KNOWN_SECRET_PREFIXES: &[(&str, &str)] = &[
    ("sk-proj-", "OpenAI project API key"),
    ("sk-ant-", "Anthropic API key"),
    ("sk_live_", "Stripe live secret key"),
    ("rk_live_", "Stripe restricted key"),
    ("ghp_", "GitHub personal access token"),
    ("gho_", "GitHub OAuth token"),
    ("ghu_", "GitHub user-to-server token"),
    ("ghs_", "GitHub server-to-server token"),
    ("github_pat_", "GitHub fine-grained PAT"),
    ("xoxb-", "Slack bot token"),
    ("xoxp-", "Slack user token"),
    ("xoxa-", "Slack app token"),
    ("xoxr-", "Slack refresh token"),
    ("-----begin rsa private key-----", "PEM RSA private key"),
    ("-----begin openssh private key-----", "OpenSSH private key"),
    ("-----begin ec private key-----", "PEM EC private key"),
    ("-----begin private key-----", "PEM private key"),
];

const SENSITIVE_ASSIGN_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "api_secret",
    "access_token",
    "auth_token",
    "bearer_token",
    "client_secret",
    "secret_key",
    "private_key",
    "webhook_secret",
    "bot_token",
    "password",
    "passwd",
];

fn detect_hardcoded_secret_literal(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    for &(prefix, label) in KNOWN_SECRET_PREFIXES {
        if let Some(pos) = lower.find(prefix) {
            let after = &line[pos + prefix.len()..];
            let token_len = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '='))
                .count();
            if prefix.starts_with("-----begin") || token_len >= 12 {
                return Some(label);
            }
        }
    }

    // AWS access key IDs (`AKIA...` / `ASIA...` 20 uppercase alphanumerics).
    if has_aws_access_key_id(line) {
        return Some("AWS access key ID");
    }

    // Google API keys (`AIza...` >= 35 chars).
    if let Some(pos) = line.find("AIza") {
        let len = line[pos..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .count();
        if len >= 35 {
            return Some("Google API key");
        }
    }

    // Sensitive assignment with high-entropy quoted string literal (`API_KEY = "..."`).
    if let Some((lhs, rhs)) = line.split_once('=').or_else(|| line.split_once(':')) {
        let lhs_lower = lhs.trim().to_ascii_lowercase();
        let is_sensitive_var = SENSITIVE_ASSIGN_KEYS
            .iter()
            .any(|k| lhs_lower.contains(k));
        if is_sensitive_var {
            if let Some(lit) = extract_quoted_literal(rhs.trim()) {
                if !is_safe_placeholder_value(lit)
                    && lit.len() >= 16
                    && shannon_entropy(lit) >= 3.4
                {
                    return Some("high-entropy secret assignment");
                }
            }
        }
    }

    None
}

fn has_aws_access_key_id(line: &str) -> bool {
    for prefix in ["AKIA", "ASIA"] {
        let mut rest = line;
        while let Some(idx) = rest.find(prefix) {
            let candidate = &rest[idx..];
            let count = candidate
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                .count();
            if count == 20 {
                return true;
            }
            rest = &candidate[prefix.len()..];
        }
    }
    false
}

fn extract_quoted_literal(rhs: &str) -> Option<&str> {
    let trimmed = rhs.trim_start();
    let quote = trimmed.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &trimmed[1..];
    let end = inner.find(quote)?;
    Some(&inner[..end])
}

fn is_safe_placeholder_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.contains("{{")
        || trimmed.contains("${")
        || trimmed.starts_with('$')
        || trimmed.starts_with('<')
        || trimmed.contains("os.environ")
        || trimmed.contains("os.getenv")
        || trimmed.contains("FABUSHI_")
    {
        return true;
    }
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("YOUR_")
        || upper.starts_with("REPLACE_")
        || upper.starts_with("EXAMPLE_")
        || upper.starts_with("DUMMY_")
        || upper.starts_with("TEST_")
        || upper.contains("CHANGEME")
        || upper.contains("PLACEHOLDER")
        || trimmed.chars().all(|c| c == '*' || c == 'x' || c == 'X')
}

fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    let bytes = s.as_bytes();
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0f64;
    for &c in &counts {
        if c > 0 {
            let p = f64::from(c) / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}
