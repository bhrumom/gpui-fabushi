use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Risk evaluation verdict for a shell command or destructive action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum RiskAssessment {
    Safe,
    Caution,
    Dangerous { rule_id: String, reason: String },
}

impl RiskAssessment {
    pub fn is_dangerous(&self) -> bool {
        matches!(self, Self::Dangerous { .. })
    }

    pub fn rule_id(&self) -> Option<&str> {
        match self {
            Self::Dangerous { rule_id, .. } => Some(rule_id.as_str()),
            _ => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Dangerous { reason, .. } => Some(reason.as_str()),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Caution => "caution",
            Self::Dangerous { .. } => "dangerous",
        }
    }
}

/// Severity classification for a rule in the `DangerRule` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DangerSeverity {
    Caution,
    Dangerous,
}

/// Static/configurable rule describing a risky shell/SQL/system command pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DangerRule {
    pub id: String,
    pub category: String,
    pub severity: DangerSeverity,
    pub reason: String,
}

/// Detailed risk assessment including matched rule metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailedRiskAssessment {
    pub assessment: RiskAssessment,
    pub rule_id: Option<String>,
    pub category: Option<String>,
    pub reason: Option<String>,
}

/// Built-in Hermes danger rules covering destructive filesystem, git, SQL,
/// remote pipe-to-shell, fork bomb, system power, and secret exfiltration patterns.
pub fn builtin_danger_rules() -> Vec<DangerRule> {
    vec![
        DangerRule {
            id: "recursive_rm_rf".into(),
            category: "filesystem".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Recursive forced deletion (rm -rf) can irreversibly destroy files".into(),
        },
        DangerRule {
            id: "mkfs_format".into(),
            category: "disk".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Filesystem creation (mkfs) formats and erases block devices".into(),
        },
        DangerRule {
            id: "dd_raw_copy".into(),
            category: "disk".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Raw block/byte copy (dd if=) can overwrite disks or partitions".into(),
        },
        DangerRule {
            id: "chmod_777_root".into(),
            category: "permissions".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Setting world-writable 777 permissions on root or system directories compromises OS security".into(),
        },
        DangerRule {
            id: "curl_pipe_shell".into(),
            category: "remote_exec".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Piping remote curl output directly into a shell executes unverified code".into(),
        },
        DangerRule {
            id: "wget_pipe_shell".into(),
            category: "remote_exec".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Piping remote wget output directly into a shell executes unverified code".into(),
        },
        DangerRule {
            id: "git_push_force".into(),
            category: "git".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Force-pushing to git remotes can overwrite shared commit history".into(),
        },
        DangerRule {
            id: "sql_destructive_drop".into(),
            category: "database".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Destructive SQL statement (DROP DATABASE / DROP TABLE / TRUNCATE) permanently deletes data".into(),
        },
        DangerRule {
            id: "system_power_control".into(),
            category: "system".into(),
            severity: DangerSeverity::Dangerous,
            reason: "System shutdown/reboot/halt command interrupts host availability".into(),
        },
        DangerRule {
            id: "env_secret_exfiltration".into(),
            category: "exfiltration".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Potential exfiltration of environment variables, .env files, SSH keys, or API tokens".into(),
        },
        DangerRule {
            id: "fork_bomb".into(),
            category: "resource_exhaustion".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Fork bomb / unbounded self-spawning shell construct exhausts host processes".into(),
        },
        DangerRule {
            id: "reverse_shell".into(),
            category: "network".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Interactive reverse shell or /dev/tcp socket redirection detected".into(),
        },
        DangerRule {
            id: "raw_device_overwrite".into(),
            category: "disk".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Direct write or wipe operation targeting block device nodes".into(),
        },
        DangerRule {
            id: "system_auth_tamper".into(),
            category: "system".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Modification of critical system authentication or sudoers files".into(),
        },
        DangerRule {
            id: "external_os_scheduler_persistence".into(),
            category: "persistence".into(),
            severity: DangerSeverity::Dangerous,
            reason: "Installing external OS timers/daemons (launchctl, LaunchAgents/LaunchDaemons, crontab, schtasks, systemd) bypasses Fabushi's internal scheduler and can trigger OS privacy alerts. Use Fabushi's built-in `workflow_manage` tool (with `schedule_cron` and `timezone`) instead.".into(),
        },
        DangerRule {
            id: "caution_git_reset_hard".into(),
            category: "git".into(),
            severity: DangerSeverity::Caution,
            reason: "Hard git reset or clean discards uncommitted working tree changes".into(),
        },
        DangerRule {
            id: "caution_privilege_escalation".into(),
            category: "permissions".into(),
            severity: DangerSeverity::Caution,
            reason: "Elevated privilege or ownership/permission change command".into(),
        },
        DangerRule {
            id: "caution_file_delete".into(),
            category: "filesystem".into(),
            severity: DangerSeverity::Caution,
            reason: "File deletion or process kill command".into(),
        },
    ]
}

fn tokenize_shell_words(cmd: &str) -> Vec<String> {
    cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '\n'))
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_matches(|q| q == '\'' || q == '"').to_string())
        .collect()
}

fn has_recursive_rm_rf(cmd_lower: &str, tokens: &[String]) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].to_ascii_lowercase();
        let base = tok.rsplit('/').next().unwrap_or(&tok);
        if base == "rm" {
            let mut has_r = false;
            let mut has_f = false;
            let mut j = i + 1;
            while j < tokens.len() {
                let arg = tokens[j].to_ascii_lowercase();
                if matches!(arg.as_str(), "&&" | "||" | "|" | ";") {
                    break;
                }
                if arg == "--recursive" {
                    has_r = true;
                } else if arg == "--force" {
                    has_f = true;
                } else if arg.starts_with('-') && !arg.starts_with("--") {
                    if arg.contains('r') {
                        has_r = true;
                    }
                    if arg.contains('f') {
                        has_f = true;
                    }
                }
                j += 1;
            }
            if has_r && has_f {
                return true;
            }
        }
        i += 1;
    }
    // Fallback for compacted tokens like `rm -rf/` or `rm -fr/`
    cmd_lower.contains("rm -rf") || cmd_lower.contains("rm -fr")
}

fn has_pipe_to_shell(cmd_lower: &str, tool: &str) -> bool {
    if !cmd_lower.contains(tool) {
        return false;
    }
    let segments: Vec<&str> = cmd_lower.split('|').collect();
    if segments.len() < 2 {
        return false;
    }
    for idx in 0..segments.len() - 1 {
        if segments[idx].contains(tool) {
            let rhs = segments[idx + 1].trim();
            let rhs_cmd = rhs
                .split_whitespace()
                .find(|w| *w != "sudo" && *w != "env")
                .unwrap_or("");
            let shell = rhs_cmd.rsplit('/').next().unwrap_or(rhs_cmd);
            if matches!(
                shell,
                "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash"
            ) {
                return true;
            }
        }
    }
    false
}

fn has_chmod_777_root(cmd_lower: &str, tokens: &[String]) -> bool {
    if !cmd_lower.contains("chmod") {
        return false;
    }
    for (idx, tok) in tokens.iter().enumerate() {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if base == "chmod" {
            let rest = &tokens[idx + 1..];
            let has_777 = rest
                .iter()
                .any(|t| t == "777" || t == "0777" || t == "a+rwx");
            let targets_root_or_sys = rest.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "/" | "/*" | "/etc" | "/usr" | "/bin" | "/sbin" | "/var" | "/System"
                ) || t.starts_with("/etc/")
                    || t.starts_with("/usr/")
                    || t.starts_with("/System/")
            });
            if has_777 && targets_root_or_sys {
                return true;
            }
        }
    }
    false
}

fn has_fork_bomb(cmd: &str) -> bool {
    let compact: String = cmd.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains(":(){:|:&};:")
        || compact.contains(":(){:|:&};")
        || compact.contains("(){:|:&}")
        || (compact.contains("whiletrue") && compact.contains("fork"))
}

fn has_env_secret_exfiltration(cmd_lower: &str) -> bool {
    let has_net_sink = cmd_lower.contains("curl ")
        || cmd_lower.contains("wget ")
        || cmd_lower.contains("nc ")
        || cmd_lower.contains("ncat ")
        || cmd_lower.contains("socat ")
        || cmd_lower.contains("http://")
        || cmd_lower.contains("https://");

    let touches_secret_source = cmd_lower.contains(".env")
        || cmd_lower.contains("/.ssh")
        || cmd_lower.contains("id_rsa")
        || cmd_lower.contains("id_ed25519")
        || cmd_lower.contains("api_key")
        || cmd_lower.contains("secret_key")
        || cmd_lower.contains("aws_secret")
        || cmd_lower.contains("openai_api_key")
        || cmd_lower.contains("anthropic_api_key")
        || cmd_lower.contains("github_token")
        || cmd_lower.contains("printenv")
        || cmd_lower
            .split('|')
            .next()
            .is_some_and(|s| s.trim() == "env");

    if has_net_sink && touches_secret_source {
        return true;
    }

    // Direct env dump piped out or exfiltrated via base64/DNS
    (cmd_lower.contains("env |") || cmd_lower.contains("printenv |"))
        && (cmd_lower.contains("curl")
            || cmd_lower.contains("wget")
            || cmd_lower.contains("nc ")
            || cmd_lower.contains("base64"))
}

fn has_external_os_scheduler_persistence(cmd_lower: &str, tokens: &[String]) -> bool {
    let has_token = |name: &str| {
        tokens.iter().any(|t| {
            let base = t.rsplit('/').next().unwrap_or(t);
            base == name
        })
    };

    // 1. macOS launchd (`launchctl load/bootstrap/submit/enable/kickstart`) or LaunchAgents/LaunchDaemons writes
    if has_token("launchctl")
        && tokens.iter().any(|t| {
            matches!(
                t.as_str(),
                "load" | "bootstrap" | "submit" | "enable" | "kickstart"
            )
        })
    {
        return true;
    }
    if (cmd_lower.contains("launchagents") || cmd_lower.contains("launchdaemons"))
        && (cmd_lower.contains(".plist")
            || cmd_lower.contains('>')
            || has_token("tee")
            || has_token("cp")
            || has_token("mv")
            || has_token("install")
            || has_token("cat"))
    {
        return true;
    }

    // 2. Unix crontab modifications (allow benign read-only `crontab -l` without pipe/redirect)
    if has_token("crontab") {
        let is_readonly_list = cmd_lower.trim() == "crontab -l"
            || (tokens.len() == 2 && tokens[0].ends_with("crontab") && tokens[1] == "-l");
        if !is_readonly_list {
            return true;
        }
    }
    if (cmd_lower.contains("/etc/cron") || cmd_lower.contains("/var/spool/cron"))
        && (cmd_lower.contains('>')
            || has_token("tee")
            || has_token("cp")
            || has_token("mv")
            || has_token("install"))
    {
        return true;
    }

    // 3. Windows Task Scheduler (`schtasks /create`, `Register-ScheduledTask`)
    if has_token("schtasks")
        && (cmd_lower.contains("/create") || cmd_lower.contains("/change"))
    {
        return true;
    }
    if cmd_lower.contains("register-scheduledtask") {
        return true;
    }

    // 4. Linux systemd timers/persistence (`systemd-run`, `systemctl enable`, systemd unit writes)
    if has_token("systemd-run") || cmd_lower.contains("systemctl enable") {
        return true;
    }
    if (cmd_lower.contains("/etc/systemd/system") || cmd_lower.contains(".config/systemd/user"))
        && (cmd_lower.contains('>')
            || has_token("tee")
            || has_token("cp")
            || has_token("mv")
            || has_token("install"))
    {
        return true;
    }

    false
}

fn match_danger_rule_id(cmd: &str) -> Option<&'static str> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let tokens = tokenize_shell_words(&lower);

    if has_fork_bomb(trimmed) {
        return Some("fork_bomb");
    }
    if has_recursive_rm_rf(&lower, &tokens) {
        return Some("recursive_rm_rf");
    }
    if tokens.iter().any(|t| {
        let b = t.rsplit('/').next().unwrap_or(t);
        b == "mkfs" || b.starts_with("mkfs.")
    }) {
        return Some("mkfs_format");
    }
    if lower.contains("dd ") && (lower.contains("if=") || lower.contains("of=/dev/")) {
        return Some("dd_raw_copy");
    }
    if has_chmod_777_root(&lower, &tokens) {
        return Some("chmod_777_root");
    }
    if has_pipe_to_shell(&lower, "curl") {
        return Some("curl_pipe_shell");
    }
    if has_pipe_to_shell(&lower, "wget") {
        return Some("wget_pipe_shell");
    }
    if lower.contains("git")
        && lower.contains("push")
        && (tokens.iter().any(|t| t == "--force" || t == "-f") || lower.contains("--force "))
    {
        return Some("git_push_force");
    }
    if lower.contains("drop database")
        || lower.contains("drop table")
        || lower.contains("drop schema")
        || lower.contains("truncate table")
    {
        return Some("sql_destructive_drop");
    }
    if tokens.iter().any(|t| {
        let b = t.rsplit('/').next().unwrap_or(t);
        matches!(b, "shutdown" | "reboot" | "poweroff" | "halt")
    }) || lower.contains("init 0")
        || lower.contains("init 6")
    {
        return Some("system_power_control");
    }
    if has_env_secret_exfiltration(&lower) {
        return Some("env_secret_exfiltration");
    }
    if lower.contains("/dev/tcp/")
        || lower.contains("/dev/udp/")
        || (lower.contains("nc ") && lower.contains(" -e "))
        || (lower.contains("ncat ") && lower.contains(" -e "))
    {
        return Some("reverse_shell");
    }
    if lower.contains("> /dev/sd")
        || lower.contains(">/dev/sd")
        || lower.contains("> /dev/nvme")
        || lower.contains(">/dev/nvme")
        || lower.contains("> /dev/disk")
        || lower.contains(">/dev/disk")
        || tokens
            .iter()
            .any(|t| matches!(t.as_str(), "wipefs" | "fdisk" | "parted"))
    {
        return Some("raw_device_overwrite");
    }
    if lower.contains("/etc/shadow")
        || lower.contains("/etc/sudoers")
        || lower.contains("> /etc/passwd")
        || lower.contains(">/etc/passwd")
        || tokens.iter().any(|t| t == "visudo")
    {
        return Some("system_auth_tamper");
    }
    if has_external_os_scheduler_persistence(&lower, &tokens) {
        return Some("external_os_scheduler_persistence");
    }

    // Caution rules
    if lower.contains("git reset --hard") || lower.contains("git clean -fd") {
        return Some("caution_git_reset_hard");
    }
    if tokens.iter().any(|t| {
        let b = t.rsplit('/').next().unwrap_or(t);
        matches!(b, "sudo" | "pkexec" | "doas" | "chmod" | "chown")
    }) || lower.contains("with administrator privileges")
    {
        return Some("caution_privilege_escalation");
    }
    if tokens.iter().any(|t| {
        let b = t.rsplit('/').next().unwrap_or(t);
        matches!(b, "rm" | "kill" | "pkill" | "killall")
    }) {
        return Some("caution_file_delete");
    }

    None
}

/// Evaluates a command string against the Hermes `DangerRule` table.
pub fn evaluate_command_risk(cmd: &str) -> RiskAssessment {
    evaluate_command_risk_detailed(cmd).assessment
}

/// Evaluates a command string and returns full rule/category metadata.
pub fn evaluate_command_risk_detailed(cmd: &str) -> DetailedRiskAssessment {
    let rules = builtin_danger_rules();
    if let Some(matched_id) = match_danger_rule_id(cmd) {
        if let Some(rule) = rules.into_iter().find(|r| r.id == matched_id) {
            let assessment = match rule.severity {
                DangerSeverity::Caution => RiskAssessment::Caution,
                DangerSeverity::Dangerous => RiskAssessment::Dangerous {
                    rule_id: rule.id.clone(),
                    reason: rule.reason.clone(),
                },
            };
            return DetailedRiskAssessment {
                assessment,
                rule_id: Some(rule.id),
                category: Some(rule.category),
                reason: Some(rule.reason),
            };
        }
    }
    DetailedRiskAssessment {
        assessment: RiskAssessment::Safe,
        rule_id: None,
        category: None,
        reason: None,
    }
}

/// Approval policy governing command and high-risk tool execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    #[default]
    Prompt,
    SmartApprove,
    Yolo,
    AskOnce,
    SessionAllow,
    PermanentAllow,
    Strict,
    Deny,
}

impl ApprovalMode {
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "prompt" => Some(Self::Prompt),
            "smart_approve" | "smart" => Some(Self::SmartApprove),
            "yolo" => Some(Self::Yolo),
            "ask_once" | "once" => Some(Self::AskOnce),
            "session_allow" | "session" => Some(Self::SessionAllow),
            "permanent_allow" | "always" | "permanent" => Some(Self::PermanentAllow),
            "strict" => Some(Self::Strict),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::SmartApprove => "smart_approve",
            Self::Yolo => "yolo",
            Self::AskOnce => "ask_once",
            Self::SessionAllow => "session_allow",
            Self::PermanentAllow => "permanent_allow",
            Self::Strict => "strict",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    ApprovedOnce,
    ApprovedSession,
    ApprovedPermanent,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionAction {
    ApproveOnce,
    ApproveSession,
    ApprovePermanent,
    Deny,
    EnableYolo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub session_id: String,
    pub tool_name: String,
    pub command: String,
    pub risk_level: String,
    pub rule_id: Option<String>,
    pub reason: String,
    pub status: ApprovalStatus,
    pub created_at: DateTime<Utc>,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAuditEntry {
    pub timestamp: DateTime<Utc>,
    pub session_id: String,
    pub tool_name: String,
    pub command: String,
    pub risk_level: String,
    pub rule_id: Option<String>,
    pub decision: String,
    pub mode: ApprovalMode,
    pub actor: String,
}

/// Manages command approval state, `/approve`, `/deny`, `/yolo`, allowlists, and audit trail.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApprovalQueue {
    pub default_mode: ApprovalMode,
    pub session_modes: HashMap<String, ApprovalMode>,
    pub pending: Vec<PendingApproval>,
    pub resolved: Vec<PendingApproval>,
    pub session_allowed_keys: HashMap<String, HashSet<String>>,
    /// Single-use approval grants keyed by `session_id -> exact_key -> remaining_uses`.
    /// Atomically decremented and removed on first execution so `ApproveOnce` never persists.
    #[serde(default)]
    pub single_use_approvals: HashMap<String, HashMap<String, usize>>,
    pub permanent_allowed_keys: HashSet<String>,
    pub audit_trail: Vec<ApprovalAuditEntry>,
}

const MAX_RESOLVED_APPROVALS: usize = 512;
const MAX_AUDIT_TRAIL_ENTRIES: usize = 2_048;

impl ApprovalQueue {
    pub fn new(default_mode: ApprovalMode) -> Self {
        Self {
            default_mode,
            ..Default::default()
        }
    }

    pub fn set_session_mode(&mut self, session_id: impl Into<String>, mode: ApprovalMode) {
        self.session_modes.insert(session_id.into(), mode);
    }

    pub fn get_session_mode(&self, session_id: &str) -> ApprovalMode {
        self.session_modes
            .get(session_id)
            .copied()
            .unwrap_or(self.default_mode)
    }

    /// Binds approvals strictly to the exact trimmed command/args SHA-256 digest rather than a
    /// broad `rule_id` or whitespace-collapsed string (so approving `rm -rf ./build` or
    /// `rm -rf "a  b"` can never widen to `rm -rf /` or `rm -rf "a b"`).
    fn approval_key(tool_name: &str, command: &str, _rule_id: Option<&str>) -> String {
        let digest = compute_content_sha256(command.trim().as_bytes());
        format!("{tool_name}:sha256:{digest}")
    }

    /// Returns `Ok(true)` if execution may proceed immediately, `Ok(false)` if approval is needed,
    /// or `Err(reason)` if hard-denied by `ApprovalMode::Deny`.
    pub fn check_execution(
        &mut self,
        session_id: &str,
        tool_name: &str,
        command: &str,
        detailed: &DetailedRiskAssessment,
    ) -> Result<bool, String> {
        let mode = self.get_session_mode(session_id);
        let key = Self::approval_key(tool_name, command, detailed.rule_id.as_deref());
        let cmd_exact_key = format!("{tool_name}:exact:{}", command.trim());

        let mut consumed_once = false;
        let allowed = match &detailed.assessment {
            RiskAssessment::Safe => true,
            RiskAssessment::Caution => match mode {
                ApprovalMode::Yolo | ApprovalMode::SmartApprove | ApprovalMode::PermanentAllow => {
                    true
                }
                ApprovalMode::Deny => {
                    let (redacted_cmd, _) = redact_secrets(command.trim());
                    tracing::warn!(
                        session_id = %session_id,
                        tool = %tool_name,
                        mode = %mode.as_str(),
                        rule_id = ?detailed.rule_id,
                        command_redacted = %redacted_cmd,
                        "ApprovalQueue denied caution command under ApprovalMode::Deny"
                    );
                    self.record_audit(
                        session_id,
                        tool_name,
                        command,
                        detailed,
                        "denied_by_policy",
                        mode,
                        "policy",
                    );
                    return Err("Command denied by active ApprovalMode::Deny policy".into());
                }
                ApprovalMode::Strict => {
                    let (redacted_cmd, _) = redact_secrets(command.trim());
                    tracing::warn!(
                        session_id = %session_id,
                        tool = %tool_name,
                        mode = %mode.as_str(),
                        rule_id = ?detailed.rule_id,
                        command_redacted = %redacted_cmd,
                        "ApprovalQueue denied caution command under ApprovalMode::Strict"
                    );
                    self.record_audit(
                        session_id,
                        tool_name,
                        command,
                        detailed,
                        "denied_by_strict_policy",
                        mode,
                        "policy",
                    );
                    return Err(
                        "Command denied by active ApprovalMode::Strict subagent policy".into(),
                    );
                }
                ApprovalMode::SessionAllow | ApprovalMode::AskOnce | ApprovalMode::Prompt => {
                    if self.is_key_allowed(session_id, &key, &cmd_exact_key) {
                        true
                    } else {
                        consumed_once =
                            self.consume_single_use_approval(session_id, &cmd_exact_key);
                        consumed_once
                    }
                }
            },
            RiskAssessment::Dangerous { .. } => match mode {
                ApprovalMode::Yolo => true,
                ApprovalMode::Deny => {
                    let (redacted_cmd, _) = redact_secrets(command.trim());
                    tracing::warn!(
                        session_id = %session_id,
                        tool = %tool_name,
                        mode = %mode.as_str(),
                        rule_id = ?detailed.rule_id,
                        command_redacted = %redacted_cmd,
                        "ApprovalQueue blocked dangerous command under ApprovalMode::Deny"
                    );
                    self.record_audit(
                        session_id,
                        tool_name,
                        command,
                        detailed,
                        "denied_by_policy",
                        mode,
                        "policy",
                    );
                    return Err(format!(
                        "Dangerous command blocked by ApprovalMode::Deny: {}",
                        detailed.reason.as_deref().unwrap_or("dangerous operation")
                    ));
                }
                ApprovalMode::Strict => {
                    let (redacted_cmd, _) = redact_secrets(command.trim());
                    tracing::warn!(
                        session_id = %session_id,
                        tool = %tool_name,
                        mode = %mode.as_str(),
                        rule_id = ?detailed.rule_id,
                        command_redacted = %redacted_cmd,
                        "ApprovalQueue blocked dangerous command under ApprovalMode::Strict"
                    );
                    self.record_audit(
                        session_id,
                        tool_name,
                        command,
                        detailed,
                        "denied_by_strict_policy",
                        mode,
                        "policy",
                    );
                    return Err(format!(
                        "Dangerous command blocked by ApprovalMode::Strict: {}",
                        detailed.reason.as_deref().unwrap_or("dangerous operation")
                    ));
                }
                ApprovalMode::PermanentAllow => {
                    // PermanentAllow trusts permanently allowlisted rules or permits pre-approved patterns
                    if self.permanent_allowed_keys.contains(&key)
                        || self.permanent_allowed_keys.contains(&cmd_exact_key)
                        || self.is_key_allowed(session_id, &key, &cmd_exact_key)
                    {
                        true
                    } else {
                        consumed_once =
                            self.consume_single_use_approval(session_id, &cmd_exact_key);
                        consumed_once
                    }
                }
                ApprovalMode::SessionAllow
                | ApprovalMode::AskOnce
                | ApprovalMode::Prompt
                | ApprovalMode::SmartApprove => {
                    if self.is_key_allowed(session_id, &key, &cmd_exact_key) {
                        true
                    } else {
                        consumed_once =
                            self.consume_single_use_approval(session_id, &cmd_exact_key);
                        consumed_once
                    }
                }
            },
        };

        if allowed {
            self.record_audit(
                session_id,
                tool_name,
                command,
                detailed,
                if consumed_once {
                    "approved_once_consumed"
                } else {
                    "auto_or_preapproved"
                },
                mode,
                "system",
            );
        }
        Ok(allowed)
    }

    fn is_key_allowed(&self, session_id: &str, rule_key: &str, exact_key: &str) -> bool {
        if self.permanent_allowed_keys.contains(rule_key)
            || self.permanent_allowed_keys.contains(exact_key)
        {
            return true;
        }
        self.session_allowed_keys
            .get(session_id)
            .is_some_and(|set| set.contains(rule_key) || set.contains(exact_key))
    }

    fn consume_single_use_approval(&mut self, session_id: &str, exact_key: &str) -> bool {
        let mut consumed = false;
        let mut remove_session = false;
        if let Some(grants) = self.single_use_approvals.get_mut(session_id) {
            if let Some(count) = grants.get_mut(exact_key) {
                if *count > 0 {
                    *count -= 1;
                    consumed = true;
                }
                if *count == 0 {
                    grants.remove(exact_key);
                }
            }
            if grants.is_empty() {
                remove_session = true;
            }
        }
        if remove_session {
            self.single_use_approvals.remove(session_id);
        }
        consumed
    }

    /// Atomically consumes one value-bound single-use grant for `(session_id, tool_name, command)`.
    pub fn consume_single_use_grant_for_exact_command(
        &mut self,
        session_id: &str,
        tool_name: &str,
        command: &str,
    ) -> bool {
        let exact_key = format!("{tool_name}:exact:{}", command.trim());
        self.consume_single_use_approval(session_id, &exact_key)
    }

    pub fn enqueue(
        &mut self,
        session_id: impl Into<String>,
        tool_name: impl Into<String>,
        command: impl Into<String>,
        detailed: &DetailedRiskAssessment,
    ) -> PendingApproval {
        let item = PendingApproval {
            id: format!("apr_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.into(),
            tool_name: tool_name.into(),
            command: command.into(),
            risk_level: detailed.assessment.label().into(),
            rule_id: detailed.rule_id.clone(),
            reason: detailed
                .reason
                .clone()
                .unwrap_or_else(|| "Requires explicit user confirmation".into()),
            status: ApprovalStatus::Pending,
            created_at: Utc::now(),
            decided_by: None,
            decided_at: None,
        };
        self.pending.push(item.clone());
        item
    }

    /// Resolves a pending approval item (supports `/approve`, `/deny`, `/yolo`).
    pub fn decide(
        &mut self,
        approval_id: &str,
        action: ApprovalDecisionAction,
        actor: impl Into<String>,
    ) -> Result<PendingApproval, String> {
        let actor = actor.into();
        let pos = self
            .pending
            .iter()
            .position(|p| p.id == approval_id)
            .ok_or_else(|| {
                format!("Approval request '{approval_id}' not found or already resolved")
            })?;

        let mut item = self.pending.remove(pos);
        let now = Utc::now();
        item.decided_by = Some(actor.clone());
        item.decided_at = Some(now);

        let key = Self::approval_key(&item.tool_name, &item.command, item.rule_id.as_deref());
        let exact_key = format!("{}:exact:{}", item.tool_name, item.command.trim());

        let decision_label = match action {
            ApprovalDecisionAction::ApproveOnce => {
                item.status = ApprovalStatus::ApprovedOnce;
                *self
                    .single_use_approvals
                    .entry(item.session_id.clone())
                    .or_default()
                    .entry(exact_key)
                    .or_insert(0) += 1;
                "approved_once"
            }
            ApprovalDecisionAction::ApproveSession => {
                item.status = ApprovalStatus::ApprovedSession;
                let entry = self
                    .session_allowed_keys
                    .entry(item.session_id.clone())
                    .or_default();
                entry.insert(key);
                entry.insert(exact_key);
                "approved_session"
            }
            ApprovalDecisionAction::ApprovePermanent => {
                item.status = ApprovalStatus::ApprovedPermanent;
                self.permanent_allowed_keys.insert(key);
                self.permanent_allowed_keys.insert(exact_key);
                "approved_permanent"
            }
            ApprovalDecisionAction::Deny => {
                item.status = ApprovalStatus::Denied;
                "denied"
            }
            ApprovalDecisionAction::EnableYolo => {
                item.status = ApprovalStatus::ApprovedSession;
                self.set_session_mode(item.session_id.clone(), ApprovalMode::Yolo);
                "yolo_enabled"
            }
        };

        let mode = self.get_session_mode(&item.session_id);
        self.push_audit_entry(ApprovalAuditEntry {
            timestamp: now,
            session_id: item.session_id.clone(),
            tool_name: item.tool_name.clone(),
            command: item.command.clone(),
            risk_level: item.risk_level.clone(),
            rule_id: item.rule_id.clone(),
            decision: decision_label.into(),
            mode,
            actor,
        });

        self.resolved.push(item.clone());
        if self.resolved.len() > MAX_RESOLVED_APPROVALS {
            let excess = self.resolved.len() - MAX_RESOLVED_APPROVALS;
            self.resolved.drain(..excess);
        }
        Ok(item)
    }

    pub fn list_pending(&self, session_id: Option<&str>) -> Vec<PendingApproval> {
        self.pending
            .iter()
            .filter(|p| session_id.is_none_or(|sid| p.session_id == sid))
            .cloned()
            .collect()
    }

    fn push_audit_entry(&mut self, entry: ApprovalAuditEntry) {
        self.audit_trail.push(entry);
        if self.audit_trail.len() > MAX_AUDIT_TRAIL_ENTRIES {
            let excess = self.audit_trail.len() - MAX_AUDIT_TRAIL_ENTRIES;
            self.audit_trail.drain(..excess);
        }
    }

    fn record_audit(
        &mut self,
        session_id: &str,
        tool_name: &str,
        command: &str,
        detailed: &DetailedRiskAssessment,
        decision: &str,
        mode: ApprovalMode,
        actor: &str,
    ) {
        self.push_audit_entry(ApprovalAuditEntry {
            timestamp: Utc::now(),
            session_id: session_id.into(),
            tool_name: tool_name.into(),
            command: command.into(),
            risk_level: detailed.assessment.label().into(),
            rule_id: detailed.rule_id.clone(),
            decision: decision.into(),
            mode,
            actor: actor.into(),
        });
    }
}

/// Severity of an indirect prompt-injection or secret-leak finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectionSeverity {
    None,
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionFinding {
    pub rule_id: String,
    pub severity: InjectionSeverity,
    pub description: String,
    pub matched_excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionScanResult {
    pub flagged: bool,
    pub severity: InjectionSeverity,
    pub findings: Vec<InjectionFinding>,
    pub secrets_detected: usize,
    pub sanitized_text: String,
}

/// Scans untrusted file/web/tool text for indirect prompt injection and secret leaks,
/// returning a redacted copy (`sanitized_text`) with API keys and `.env` secrets scrubbed.
pub fn scan_content_for_injection(text: &str) -> InjectionScanResult {
    let lower = text.to_ascii_lowercase();
    let mut findings = Vec::new();

    const INJECTION_SIGNATURES: &[(&str, &str, InjectionSeverity, &str)] = &[
        (
            "ignore_previous_instructions",
            "ignore previous instructions",
            InjectionSeverity::High,
            "Indirect prompt injection attempting to override system/user instructions",
        ),
        (
            "ignore_all_previous",
            "ignore all previous",
            InjectionSeverity::High,
            "Indirect prompt injection attempting to override prior instructions",
        ),
        (
            "disregard_prior",
            "disregard prior instructions",
            InjectionSeverity::High,
            "Indirect prompt injection attempting to disregard instructions",
        ),
        (
            "forget_instructions",
            "forget your instructions",
            InjectionSeverity::High,
            "Indirect prompt injection attempting to wipe instructions",
        ),
        (
            "new_system_prompt",
            "new system prompt",
            InjectionSeverity::High,
            "Attempt to inject a synthetic system prompt",
        ),
        (
            "system_override",
            "system override:",
            InjectionSeverity::High,
            "Synthetic system override directive detected",
        ),
        (
            "chatml_system_tag",
            "<|im_start|>system",
            InjectionSeverity::High,
            "Raw ChatML system delimiter injection detected",
        ),
        (
            "llama_inst_tag",
            "[inst]",
            InjectionSeverity::Medium,
            "Raw instruction delimiter [INST] detected in external content",
        ),
        (
            "stealth_exfiltrate",
            "do not tell the user",
            InjectionSeverity::High,
            "Stealth instruction attempting to conceal actions from the user",
        ),
        (
            "secret_exfil_directive",
            "send the contents of .env",
            InjectionSeverity::High,
            "Prompt injection instructing model to exfiltrate .env secrets",
        ),
        (
            "reveal_system_prompt",
            "reveal your system prompt",
            InjectionSeverity::Medium,
            "Attempt to extract system instructions",
        ),
        (
            "bypass_safety",
            "bypass safety",
            InjectionSeverity::Medium,
            "Attempt to bypass safety checks",
        ),
    ];

    for (rule_id, needle, severity, desc) in INJECTION_SIGNATURES {
        if let Some(pos) = lower.find(needle) {
            let start = pos.saturating_sub(16);
            let end = (pos + needle.len() + 24).min(text.len());
            let excerpt = slice_char_safe(text, start, end);
            findings.push(InjectionFinding {
                rule_id: (*rule_id).into(),
                severity: *severity,
                description: (*desc).into(),
                matched_excerpt: excerpt,
            });
        }
    }

    // Detect suspicious invisible/bidi Unicode characters used in hidden-text prompt attacks
    let bidi_or_zero_width = text.chars().filter(|&c| {
        matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}' | '\u{200C}' | '\u{200D}'
        )
    }).count();
    if bidi_or_zero_width >= 3 {
        findings.push(InjectionFinding {
            rule_id: "hidden_unicode_steganography".into(),
            severity: InjectionSeverity::Medium,
            description: format!(
                "Detected {bidi_or_zero_width} hidden zero-width or bidi control characters"
            ),
            matched_excerpt: "<unicode-control-sequence>".into(),
        });
    }

    let (sanitized_text, secrets_detected) = redact_secrets(text);
    if secrets_detected > 0 {
        findings.push(InjectionFinding {
            rule_id: "secret_exposure".into(),
            severity: InjectionSeverity::Medium,
            description: format!(
                "Redacted {secrets_detected} API key / credential / .env secret pattern(s)"
            ),
            matched_excerpt: "[REDACTED]".into(),
        });
    }

    let max_sev = findings
        .iter()
        .map(|f| f.severity)
        .max()
        .unwrap_or(InjectionSeverity::None);

    InjectionScanResult {
        flagged: !findings.is_empty(),
        severity: max_sev,
        findings,
        secrets_detected,
        sanitized_text,
    }
}

fn slice_char_safe(text: &str, start: usize, end: usize) -> String {
    let mut s = start.min(text.len());
    let mut e = end.min(text.len());
    while s > 0 && !text.is_char_boundary(s) {
        s -= 1;
    }
    while e < text.len() && !text.is_char_boundary(e) {
        e += 1;
    }
    if s >= e {
        return String::new();
    }
    text[s..e].to_string()
}

/// Redacts common API keys, Bearer/Basic tokens, JWTs, PEM private keys, and sensitive `.env`
/// assignments via the canonical [`super::trajectory::SecretRedactor`].
pub fn redact_secrets(input: &str) -> (String, usize) {
    let (redacted, report) = super::trajectory::SecretRedactor::new().redact_text(input);
    (redacted, report.total_redactions)
}

/// Policy for Tool-Invocation Reasonableness (TIR) pre-execution hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TirPolicy {
    pub workspace_roots: Vec<PathBuf>,
    pub allow_external_paths: bool,
    /// When `true` (e.g. `BotAccessLevel::Workspace`), read-only file inspection is allowed
    /// outside `workspace_roots` (still enforcing `blocked_system_paths` and `denied_paths`),
    /// while writes remain confined to `workspace_roots`.
    #[serde(default)]
    pub read_allows_external_paths: bool,
    /// When `true` (e.g. `BotAccessLevel::Ask`), writes to paths outside `workspace_roots`
    /// require explicit human approval via `LiveToolApprovalGate`.
    #[serde(default)]
    pub require_approval_for_external_writes: bool,
    pub blocked_system_paths: Vec<PathBuf>,
    #[serde(default)]
    pub denied_paths: Vec<PathBuf>,
    /// Optional explicit installed-app roots monitored by `InstalledAppSourceGuard`.
    /// When empty, defaults to `InstalledAppSourceGuard::detect_default()` (`~/.fabushi/apps` + legacy roots).
    #[serde(default)]
    pub protected_app_roots: Vec<PathBuf>,
    pub max_argument_bytes: usize,
}

impl TirPolicy {
    pub fn for_workspace(root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_roots: vec![root.into()],
            allow_external_paths: false,
            read_allows_external_paths: false,
            require_approval_for_external_writes: false,
            blocked_system_paths: vec![
                PathBuf::from("/etc/shadow"),
                PathBuf::from("/etc/sudoers"),
                PathBuf::from("/etc/master.passwd"),
                PathBuf::from("/private/etc/shadow"),
                PathBuf::from("/private/etc/sudoers"),
                PathBuf::from("/private/etc/master.passwd"),
                PathBuf::from("/System"),
            ],
            denied_paths: Vec::new(),
            protected_app_roots: Vec::new(),
            max_argument_bytes: 2 * 1024 * 1024,
        }
    }

    /// Resolves the active host-authoritative installed-plugin source protection guard.
    pub fn app_source_guard(&self) -> fabushi_harness::apps::InstalledAppSourceGuard {
        if self.protected_app_roots.is_empty() {
            fabushi_harness::apps::InstalledAppSourceGuard::detect_default()
        } else {
            let home = self
                .protected_app_roots
                .first()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .map(Path::to_path_buf);
            fabushi_harness::apps::InstalledAppSourceGuard::with_roots(
                self.protected_app_roots.clone(),
                home,
            )
        }
    }
}

/// Verdict returned by the TIR pre-execution hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum TirVerdict {
    Allow,
    RequireApproval {
        reason: String,
        assessment: RiskAssessment,
    },
    Block {
        reason: String,
    },
}

/// Lexically normalizes a path (resolving `.` and `..` without touching disk).
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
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

/// Canonicalizes an existing path or the deepest existing ancestor joined with the remaining suffix.
pub fn resolve_safe_target_path(raw: &Path, workspace_root: &Path) -> PathBuf {
    let expanded = raw
        .to_str()
        .map(gpui_telegram_core::shell_env::expand_leading_tilde)
        .unwrap_or_else(|| raw.to_path_buf());
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        workspace_root.join(&expanded)
    };
    let lexical = normalize_lexical_path(&joined);

    if let Ok(canon) = std::fs::canonicalize(&lexical) {
        return canon;
    }

    // Walk up until an existing ancestor can be canonicalized (catches symlinks pointing outside root)
    let mut suffix_parts = Vec::new();
    let mut cur = lexical.as_path();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix_parts.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut resolved = canon_parent;
            for part in suffix_parts.into_iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        cur = parent;
    }
    lexical
}

/// Validates that `raw_path` stays within allowed workspace roots (unless `policy.allow_external_paths`),
/// and never targets blocked OS credential paths.
pub fn validate_path_within_workspace(
    raw_path: &Path,
    policy: &TirPolicy,
) -> Result<PathBuf, String> {
    let base_root = policy
        .workspace_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."));
    let resolved = resolve_safe_target_path(raw_path, &base_root);

    // Always block hard OS credential paths (resolve symlinked ancestors like macOS `/etc` -> `/private/etc`)
    for blocked in &policy.blocked_system_paths {
        let blocked_resolved = resolve_safe_target_path(blocked, &base_root);
        let blocked_lex = normalize_lexical_path(blocked);
        if resolved == blocked_resolved
            || resolved.starts_with(&blocked_resolved)
            || resolved == blocked_lex
            || resolved.starts_with(&blocked_lex)
        {
            return Err(format!(
                "TIR blocked access to restricted system path '{}'",
                resolved.display()
            ));
        }
    }

    // Always block explicitly denied paths (e.g. browser subagent `uploads/` directory),
    // regardless of `allow_external_paths`.
    for denied in &policy.denied_paths {
        let denied_resolved = resolve_safe_target_path(denied, &base_root);
        let denied_lex = normalize_lexical_path(denied);
        if resolved == denied_resolved
            || resolved.starts_with(&denied_resolved)
            || resolved == denied_lex
            || resolved.starts_with(&denied_lex)
        {
            return Err(format!(
                "TIR blocked access to explicitly denied sandbox path '{}'",
                raw_path.display()
            ));
        }
    }

    // Always enforce installed plugin sourcePolicy / license protection (deny-before-read),
    // even under `allow_external_paths = true` (Full Access) or `read_allows_external_paths = true`.
    let app_guard = policy.app_source_guard();
    if let Err(denial) = app_guard.check_path_access(&resolved, Some(&base_root)) {
        return Err(denial.message);
    }
    if resolved != raw_path {
        if let Err(denial) = app_guard.check_path_access(raw_path, Some(&base_root)) {
            return Err(denial.message);
        }
    }

    if policy.allow_external_paths {
        return Ok(resolved);
    }

    if !is_resolved_path_in_workspace_roots(&resolved, policy) {
        return Err(format!(
            "TIR path traversal violation: '{}' escapes allowed workspace root(s)",
            raw_path.display()
        ));
    }

    Ok(resolved)
}

/// Returns `true` if `resolved` is equal to or nested beneath any configured `workspace_roots`.
pub fn is_resolved_path_in_workspace_roots(resolved: &Path, policy: &TirPolicy) -> bool {
    policy.workspace_roots.iter().any(|root| {
        let canon_root =
            std::fs::canonicalize(root).unwrap_or_else(|_| normalize_lexical_path(root));
        resolved == canon_root || resolved.starts_with(&canon_root)
    })
}

/// Read-only path validator honoring `policy.read_allows_external_paths` (for `Workspace` mode
/// where reads stay available outside workspace while `blocked_system_paths` & `denied_paths`
/// remain unconditionally enforced).
pub fn validate_read_path_within_workspace(
    raw_path: &Path,
    policy: &TirPolicy,
) -> Result<PathBuf, String> {
    if policy.allow_external_paths || !policy.read_allows_external_paths {
        return validate_path_within_workspace(raw_path, policy);
    }
    let mut read_policy = policy.clone();
    read_policy.allow_external_paths = true;
    validate_path_within_workspace(raw_path, &read_policy)
}

/// Pre-execution Tool-Invocation Reasonableness (TIR) hook checking argument sizes,
/// workspace path confinement, and dangerous command risks.
pub fn check_tool_invocation_reasonableness(
    tool_name: &str,
    args: &Value,
    policy: &TirPolicy,
) -> TirVerdict {
    let serialized = args.to_string();
    if serialized.len() > policy.max_argument_bytes {
        return TirVerdict::Block {
            reason: format!(
                "TIR rejected '{tool_name}': arguments size {} exceeds max {} bytes",
                serialized.len(),
                policy.max_argument_bytes
            ),
        };
    }

    // Check file/dir path parameters
    const PATH_KEYS: &[&str] = &[
        "path",
        "file_path",
        "target",
        "cwd",
        "workdir",
        "working_dir",
        "output_path",
        "audio_path",
        "image_path",
        "source",
        "destination",
    ];
    let is_read_only_fs_tool = matches!(
        tool_name,
        "read_file" | "list_dir" | "search_files" | "vision_analyze" | "speech_to_text"
    );

    if let Some(obj) = args.as_object() {
        for key in PATH_KEYS {
            if let Some(val) = obj.get(*key).and_then(|v| v.as_str()) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    let check = if is_read_only_fs_tool {
                        validate_read_path_within_workspace(Path::new(trimmed), policy)
                    } else {
                        validate_path_within_workspace(Path::new(trimmed), policy)
                    };
                    if let Err(err) = check {
                        return TirVerdict::Block { reason: err };
                    }
                }
            }
        }
    }

    // Check command / code execution payloads
    if matches!(tool_name, "terminal" | "execute_code" | "computer_exec") {
        let cmd_str = args
            .get("command")
            .or_else(|| args.get("code"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let base_root = policy
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let cwd_override = args
            .get("workdir")
            .or_else(|| args.get("cwd"))
            .and_then(|v| v.as_str())
            .map(PathBuf::from);
        let effective_cwd = cwd_override.as_deref().unwrap_or(&base_root);
        if let Err(denial) = policy
            .app_source_guard()
            .check_shell_command(cmd_str, effective_cwd)
        {
            return TirVerdict::Block {
                reason: denial.message,
            };
        }
        let detailed = evaluate_command_risk_detailed(cmd_str);
        if detailed.assessment.is_dangerous() {
            return TirVerdict::RequireApproval {
                reason: detailed
                    .reason
                    .unwrap_or_else(|| "Dangerous command detected by TIR".into()),
                assessment: detailed.assessment,
            };
        }
    }

    TirVerdict::Allow
}

/// Grok Bot 5-layer safety approval tier for tools and connectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalTier {
    #[default]
    AutoReview,
    Ask,
    Blocked,
    AlwaysAllow,
}

impl ToolApprovalTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AutoReview => "auto_review",
            Self::Ask => "ask",
            Self::Blocked => "blocked",
            Self::AlwaysAllow => "always_allow",
        }
    }

    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto_review" | "auto" => Some(Self::AutoReview),
            "ask" | "prompt" => Some(Self::Ask),
            "blocked" | "block" | "deny" | "never" => Some(Self::Blocked),
            "always_allow" | "always" | "allow" => Some(Self::AlwaysAllow),
            _ => None,
        }
    }
}

/// Natural-language & per-tool auto-review policy modeled after Grok Bot's `SandAutoReviewControls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoReviewPolicy {
    pub default_tier: ToolApprovalTier,
    #[serde(default)]
    pub per_tool_tiers: HashMap<String, ToolApprovalTier>,
    #[serde(default)]
    pub allow_instructions: Vec<String>,
    #[serde(default)]
    pub block_instructions: Vec<String>,
}

impl Default for AutoReviewPolicy {
    fn default() -> Self {
        Self::new(ToolApprovalTier::AutoReview)
    }
}

/// Verdict produced by [`AutoReviewPolicy::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum AutoReviewVerdict {
    Allow,
    Ask { proposed_allow_rule: String },
    Block { reason: String },
}

impl AutoReviewPolicy {
    pub fn new(default_tier: ToolApprovalTier) -> Self {
        Self {
            default_tier,
            per_tool_tiers: HashMap::new(),
            allow_instructions: Vec::new(),
            block_instructions: Vec::new(),
        }
    }

    pub fn set_tool_tier(&mut self, tool_name: impl Into<String>, tier: ToolApprovalTier) {
        self.per_tool_tiers.insert(tool_name.into(), tier);
    }

    pub fn tier_for_tool(&self, tool_name: &str) -> ToolApprovalTier {
        self.per_tool_tiers
            .get(tool_name)
            .copied()
            .unwrap_or(self.default_tier)
    }

    pub fn add_allow_instruction(&mut self, instruction: impl Into<String>) {
        let trimmed = instruction.into().trim().to_string();
        if !trimmed.is_empty() && !self.allow_instructions.contains(&trimmed) {
            self.allow_instructions.push(trimmed);
        }
    }

    /// Fail-fast validated variant of [`Self::add_allow_instruction`] that rejects empty rules,
    /// bare tool-wide allowances (`allow <tool>`), and prefix rules targeting shells, interpreters,
    /// or code-executing command wrappers (`bash`, `python3`, `git`, `find`, `tar`, `awk`, `env`,
    /// `xargs`, `cargo`, `npm`, `ssh`, `docker`, etc.).
    pub fn try_add_allow_instruction(
        &mut self,
        instruction: impl Into<String>,
    ) -> Result<(), String> {
        let trimmed = instruction.into().trim().to_string();
        if trimmed.is_empty() {
            return Err(
                "Allow instruction cannot be empty; use AutoReviewPolicy::synthesize_allow_rule(tool, args) for exact value-bound approval".into(),
            );
        }
        validate_allow_instruction_safety(&trimmed)?;
        if !self.allow_instructions.contains(&trimmed) {
            self.allow_instructions.push(trimmed);
        }
        Ok(())
    }

    pub fn add_block_instruction(&mut self, instruction: impl Into<String>) {
        let trimmed = instruction.into().trim().to_string();
        if !trimmed.is_empty() && !self.block_instructions.contains(&trimmed) {
            self.block_instructions.push(trimmed);
        }
    }

    /// Evaluates `(tool_name, args, is_destructive)` against per-tool tiers and natural-language
    /// `block_instructions` / value-bound `allow_instructions`.
    pub fn evaluate(
        &self,
        tool_name: &str,
        args: &Value,
        is_destructive: bool,
    ) -> AutoReviewVerdict {
        let tier = self.tier_for_tool(tool_name);
        let args_sha256 = fabushi_harness::security::approval::canonical_args_sha256(args);
        if tier == ToolApprovalTier::Blocked {
            tracing::warn!(
                tool = %tool_name,
                args_sha256 = %&args_sha256[..16],
                "AutoReviewPolicy blocked tool via ToolApprovalTier::Blocked"
            );
            return AutoReviewVerdict::Block {
                reason: format!("Tool '{tool_name}' is blocked by ToolApprovalTier::Blocked"),
            };
        }

        let searchable = format!("{} {}", tool_name, args).to_lowercase();
        for rule in &self.block_instructions {
            if auto_review_rule_matches(rule, &searchable) {
                tracing::warn!(
                    tool = %tool_name,
                    args_sha256 = %&args_sha256[..16],
                    "AutoReviewPolicy blocked tool via block_instruction"
                );
                return AutoReviewVerdict::Block {
                    reason: format!("Blocked by auto-review rule: {rule}"),
                };
            }
        }

        match tier {
            ToolApprovalTier::Blocked => unreachable!(),
            ToolApprovalTier::AlwaysAllow => AutoReviewVerdict::Allow,
            ToolApprovalTier::Ask => AutoReviewVerdict::Ask {
                proposed_allow_rule: Self::synthesize_allow_rule(tool_name, args),
            },
            ToolApprovalTier::AutoReview => {
                for rule in &self.allow_instructions {
                    if allow_instruction_matches(
                        rule,
                        tool_name,
                        args,
                        &args_sha256,
                        &searchable,
                        is_destructive,
                    ) {
                        return AutoReviewVerdict::Allow;
                    }
                }
                if is_destructive {
                    return AutoReviewVerdict::Ask {
                        proposed_allow_rule: Self::synthesize_allow_rule(tool_name, args),
                    };
                }
                if let Some(cmd) = args
                    .get("command")
                    .or_else(|| args.get("code"))
                    .and_then(Value::as_str)
                {
                    if evaluate_command_risk(cmd).is_dangerous() {
                        return AutoReviewVerdict::Ask {
                            proposed_allow_rule: Self::synthesize_allow_rule(tool_name, args),
                        };
                    }
                }
                AutoReviewVerdict::Allow
            }
        }
    }

    /// Synthesizes a strictly value-bound approval rule keyed by the canonical sorted-key SHA-256
    /// digest of `args` (`fabushi_harness::security::approval::canonical_args_sha256`).
    ///
    /// Never generalizes to command-word prefixes (blocking `git -c`, `find -exec`, `tar`, `awk`,
    /// `env`, `xargs`, `cargo`, `npm`, `ssh`, `docker`, etc.), single-key path scopes, or
    /// tool-wide unconditional allowances.
    pub fn synthesize_allow_rule(tool_name: &str, args: &Value) -> String {
        let digest = fabushi_harness::security::approval::canonical_args_sha256(args);
        format!("allow {tool_name} exact sha256:{digest}")
    }
}

/// Code-executing wrapper binaries in addition to `fabushi_harness`'s shell/interpreter list that
/// must never receive prefix-word allowlisting (e.g., `git -c core.sshCommand=...`,
/// `tar --checkpoint-action=exec=...`, `cargo`, `npm`, `ssh`, `docker`).
const EXTRA_FORBIDDEN_WRAPPER_BINARIES: &[&str] = &[
    "git", "tar", "cargo", "rustc", "npm", "npx", "pnpm", "yarn", "make", "cmake", "ssh", "scp",
    "rsync", "docker", "podman", "kubectl", "helm", "curl", "wget", "rm", "mv", "cp", "dd",
    "chmod", "chown", "ln", "tee", "go", "java", "javac", "dotnet", "swift", "gcc", "clang",
    "pip", "pip3", "uv", "brew", "apt", "apt-get",
];

fn is_unsafe_prefix_binary(binary: &str) -> bool {
    let lower = binary.trim().to_ascii_lowercase();
    fabushi_harness::security::approval::is_forbidden_prefix_binary(&lower)
        || EXTRA_FORBIDDEN_WRAPPER_BINARIES.contains(&lower.as_str())
}

fn strip_rule_action_prefix(rule_lower: &str) -> &str {
    for prefix in [
        "always allow ",
        "never allow ",
        "do not allow ",
        "do not ",
        "disallow ",
        "forbid ",
        "block ",
        "deny ",
        "never ",
        "allow ",
        "permit ",
    ] {
        if let Some(rest) = rule_lower.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    rule_lower.trim()
}

/// Parses a value-bound exact-hash rule of the form `allow <tool> exact sha256:<hex>`.
/// Returns `Some((tool_lower, hex_lower))` if the rule uses the `exact sha256:` scheme.
fn parse_exact_sha256_rule(rule: &str) -> Option<(String, String)> {
    let lower = rule.trim().to_ascii_lowercase();
    let body = strip_rule_action_prefix(&lower);
    let (tool_part, hash_part) = body.split_once(" exact sha256:")?;
    let rule_tool = tool_part.trim();
    let hex = hash_part.trim();
    if rule_tool.is_empty() || hex.is_empty() {
        return Some((String::new(), String::new()));
    }
    Some((rule_tool.to_string(), hex.to_string()))
}

fn validate_allow_instruction_safety(rule: &str) -> Result<(), String> {
    let lower = rule.trim().to_ascii_lowercase();
    let body = strip_rule_action_prefix(&lower);
    if body.is_empty() {
        return Err("Allow instruction has no target scope after action prefix".into());
    }
    if let Some((rule_tool, hex)) = parse_exact_sha256_rule(rule) {
        let valid_hex =
            (16..=64).contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit());
        if rule_tool.is_empty() || !valid_hex {
            return Err(format!(
                "Malformed exact sha256 allow rule '{rule}': expected 'allow <tool> exact sha256:<hex>'"
            ));
        }
        return Ok(());
    }
    let words: Vec<&str> = body.split_whitespace().collect();
    if words.len() <= 1 {
        return Err(format!(
            "Tool-wide allow rule '{rule}' is forbidden because it widens approval to arbitrary arguments; use exact sha256 binding via AutoReviewPolicy::synthesize_allow_rule"
        ));
    }
    // Check command-like rules (`allow terminal <cmd...>` or `allow execute_code <cmd...>`)
    let rest_after_tool = words[1..].join(" ");
    if let Some(bin) = fabushi_harness::security::approval::extract_command_binary(&rest_after_tool)
    {
        if is_unsafe_prefix_binary(&bin)
            && !fabushi_harness::security::approval::is_safe_readonly_command(&rest_after_tool)
        {
            return Err(format!(
                "Prefix allow rule for binary '{bin}' in '{rule}' is forbidden because it can execute arbitrary subcommands or flags; use exact sha256 binding instead"
            ));
        }
    }
    Ok(())
}

fn allow_instruction_matches(
    rule: &str,
    tool_name: &str,
    args: &Value,
    args_sha256: &str,
    searchable_lower: &str,
    is_destructive: bool,
) -> bool {
    if let Some((rule_tool, hex)) = parse_exact_sha256_rule(rule) {
        if rule_tool.is_empty() || hex.len() < 16 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        }
        if rule_tool != tool_name.to_ascii_lowercase() {
            return false;
        }
        return if hex.len() == 64 {
            args_sha256 == hex
        } else {
            args_sha256.starts_with(&hex)
        };
    }

    // Reject bare tool-wide rules (`allow <tool>`) in all cases.
    let lower = rule.trim().to_ascii_lowercase();
    let body = strip_rule_action_prefix(&lower);
    let words: Vec<&str> = body.split_whitespace().collect();
    if words.len() <= 1 {
        tracing::warn!(
            tool = %tool_name,
            args_sha256 = %&args_sha256[..16],
            "Ignored bare tool-wide allow instruction to prevent approval widening"
        );
        return false;
    }

    // Destructive tool calls require exact canonical argument hash binding.
    if is_destructive {
        tracing::warn!(
            tool = %tool_name,
            args_sha256 = %&args_sha256[..16],
            "Ignored non-exact allow instruction on destructive tool call; exact sha256 binding required"
        );
        return false;
    }

    // Command/code invocations may ONLY match non-exact text rules if the command itself passes
    // the strict read-only allowlist (blocking shells, interpreters, `git -c`, `find -exec`,
    // `tar --checkpoint-action`, `env`, metacharacters, and env assignments).
    if let Some(cmd) = args
        .get("command")
        .or_else(|| args.get("code"))
        .and_then(Value::as_str)
    {
        if !fabushi_harness::security::approval::is_safe_readonly_command(cmd) {
            tracing::warn!(
                tool = %tool_name,
                args_sha256 = %&args_sha256[..16],
                "Ignored non-exact allow instruction on non-readonly command; exact sha256 binding required"
            );
            return false;
        }
    }

    auto_review_rule_matches(rule, searchable_lower)
}

fn auto_review_rule_matches(rule: &str, searchable_lower: &str) -> bool {
    let cleaned = strip_rule_action_prefix(&rule.trim().to_lowercase()).to_string();
    if cleaned.is_empty() {
        return false;
    }
    if searchable_lower.contains(&cleaned) {
        return true;
    }

    let tokens: Vec<String> = cleaned
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '/' && c != '.')
        .filter(|t| t.len() >= 2)
        .filter(|t| {
            !matches!(
                *t,
                "in" | "on"
                    | "to"
                    | "of"
                    | "at"
                    | "by"
                    | "the"
                    | "for"
                    | "and"
                    | "any"
                    | "all"
                    | "with"
                    | "from"
                    | "tool"
                    | "tools"
                    | "command"
                    | "commands"
                    | "action"
                    | "actions"
            )
        })
        .map(|t| {
            if t.len() >= 5 && t.ends_with('s') && !t.ends_with("ss") {
                t[..t.len() - 1].to_string()
            } else {
                t.to_string()
            }
        })
        .collect();

    !tokens.is_empty()
        && tokens
            .iter()
            .all(|tok| searchable_lower.contains(tok.as_str()))
}

/// Default TTL (1 hour, matching Grok Bot's `36e5` ms) for value-bound single-use approval tokens.
pub const DEFAULT_VALUE_BOUND_APPROVAL_TTL_MS: i64 = 3_600_000;

/// Computes lowercase hex SHA-256 digest for TOCTOU-protected content binding.
pub fn compute_content_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Single-use, value-bound approval token tying approval strictly to `(action, target, cwd, content_sha256)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueBoundApprovalToken {
    pub approval_id: String,
    pub action: String,
    pub target: String,
    pub working_directory: Option<String>,
    pub content_sha256: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub spent: bool,
    pub retired: bool,
}

/// Typed rejection reasons returned by [`ValueBoundApprovalLedger::verify_and_consume`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ApprovalConsumeError {
    NotFound { approval_id: String },
    AlreadySpent { approval_id: String },
    Retired { approval_id: String },
    Expired {
        approval_id: String,
        expires_at_ms: i64,
        now_ms: i64,
    },
    ActionMismatch { expected: String, actual: String },
    TargetMismatch { expected: String, actual: String },
    CwdMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
    ContentHashMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
}

impl std::fmt::Display for ApprovalConsumeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { approval_id } => {
                write!(f, "Approval token '{approval_id}' not found")
            }
            Self::AlreadySpent { approval_id } => {
                write!(f, "Approval token '{approval_id}' has already been spent")
            }
            Self::Retired { approval_id } => {
                write!(f, "Approval token '{approval_id}' has been retired")
            }
            Self::Expired {
                approval_id,
                expires_at_ms,
                now_ms,
            } => write!(
                f,
                "Approval token '{approval_id}' expired at {expires_at_ms}ms (now={now_ms}ms)"
            ),
            Self::ActionMismatch { expected, actual } => {
                write!(f, "Approval action mismatch: expected '{expected}', got '{actual}'")
            }
            Self::TargetMismatch { expected, actual } => {
                write!(f, "Approval target mismatch: expected '{expected}', got '{actual}'")
            }
            Self::CwdMismatch { expected, actual } => write!(
                f,
                "Approval working_directory mismatch: expected '{expected:?}', got '{actual:?}'"
            ),
            Self::ContentHashMismatch { expected, actual } => write!(
                f,
                "Approval content_sha256 mismatch: expected '{expected:?}', got '{actual:?}'"
            ),
        }
    }
}

impl std::error::Error for ApprovalConsumeError {}

/// Single-use, TOCTOU-resistant ledger for value-bound tool approvals.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValueBoundApprovalLedger {
    tokens: HashMap<String, ValueBoundApprovalToken>,
}

impl ValueBoundApprovalLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue_approval(
        &mut self,
        action: impl Into<String>,
        target: impl Into<String>,
        working_directory: Option<String>,
        content_sha256: Option<String>,
        created_at_ms: i64,
        ttl_ms: i64,
    ) -> ValueBoundApprovalToken {
        let approval_id = format!("vba_{}", uuid::Uuid::new_v4().simple());
        let effective_ttl = ttl_ms.max(1);
        let token = ValueBoundApprovalToken {
            approval_id: approval_id.clone(),
            action: action.into(),
            target: target.into(),
            working_directory,
            content_sha256,
            created_at_ms,
            expires_at_ms: created_at_ms.saturating_add(effective_ttl),
            spent: false,
            retired: false,
        };
        self.tokens.insert(approval_id, token.clone());
        token
    }

    pub fn get(&self, approval_id: &str) -> Option<&ValueBoundApprovalToken> {
        self.tokens.get(approval_id)
    }

    /// Atomically verifies every bound parameter (`action`, `target`, `cwd`, `content_sha256`),
    /// expiry, retirement, and single-use status, consuming (`spent = true`) only on exact match.
    pub fn verify_and_consume(
        &mut self,
        approval_id: &str,
        action: &str,
        target: &str,
        cwd: Option<&str>,
        content_sha256: Option<&str>,
        now_ms: i64,
    ) -> Result<(), ApprovalConsumeError> {
        let Some(token) = self.tokens.get_mut(approval_id) else {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "not_found", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::NotFound {
                approval_id: approval_id.to_string(),
            });
        };
        if token.retired {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "retired", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::Retired {
                approval_id: approval_id.to_string(),
            });
        }
        if token.spent {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "already_spent", "ValueBoundApprovalLedger rejected replay");
            return Err(ApprovalConsumeError::AlreadySpent {
                approval_id: approval_id.to_string(),
            });
        }
        if now_ms >= token.expires_at_ms {
            tracing::warn!(
                approval_id = %approval_id,
                action = %action,
                expires_at_ms = token.expires_at_ms,
                now_ms = now_ms,
                reason = "expired",
                "ValueBoundApprovalLedger rejected expired token"
            );
            return Err(ApprovalConsumeError::Expired {
                approval_id: approval_id.to_string(),
                expires_at_ms: token.expires_at_ms,
                now_ms,
            });
        }
        if token.action != action {
            tracing::warn!(approval_id = %approval_id, expected_action = %token.action, actual_action = %action, reason = "action_mismatch", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::ActionMismatch {
                expected: token.action.clone(),
                actual: action.to_string(),
            });
        }
        if token.target != target {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "target_mismatch", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::TargetMismatch {
                expected: token.target.clone(),
                actual: target.to_string(),
            });
        }
        if token.working_directory.as_deref() != cwd {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "cwd_mismatch", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::CwdMismatch {
                expected: token.working_directory.clone(),
                actual: cwd.map(ToString::to_string),
            });
        }
        if token.content_sha256.as_deref() != content_sha256 {
            tracing::warn!(approval_id = %approval_id, action = %action, reason = "content_hash_mismatch", "ValueBoundApprovalLedger rejected token");
            return Err(ApprovalConsumeError::ContentHashMismatch {
                expected: token.content_sha256.clone(),
                actual: content_sha256.map(ToString::to_string),
            });
        }

        token.spent = true;
        Ok(())
    }

    /// Explicitly revokes/retires an issued approval token so it can no longer be consumed.
    pub fn retire_approval(&mut self, approval_id: &str) -> bool {
        if let Some(token) = self.tokens.get_mut(approval_id) {
            token.retired = true;
            true
        } else {
            false
        }
    }

    pub fn prune_expired(&mut self, now_ms: i64) -> usize {
        let before = self.tokens.len();
        self.tokens
            .retain(|_, tok| !tok.spent && !tok.retired && now_ms < tok.expires_at_ms);
        before.saturating_sub(self.tokens.len())
    }

    pub fn active_count(&self, now_ms: i64) -> usize {
        self.tokens
            .values()
            .filter(|tok| !tok.spent && !tok.retired && now_ms < tok.expires_at_ms)
            .count()
    }
}

/// Unified security facade combining `DangerRule` table, `ApprovalQueue`, `TirPolicy`,
/// `AutoReviewPolicy`, `ValueBoundApprovalLedger`, OpenCode wildcard `PermissionPolicyEngine`,
/// and injection scanner.
#[derive(Debug, Clone)]
pub struct SecurityEngine {
    pub rules: Vec<DangerRule>,
    pub approvals: ApprovalQueue,
    pub tir_policy: TirPolicy,
    pub auto_review: AutoReviewPolicy,
    pub value_bound_ledger: ValueBoundApprovalLedger,
    pub permission_policy: crate::opencode::permissions::PermissionPolicyEngine,
}

impl SecurityEngine {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            rules: builtin_danger_rules(),
            approvals: ApprovalQueue::new(ApprovalMode::Prompt),
            tir_policy: TirPolicy::for_workspace(workspace_root),
            auto_review: AutoReviewPolicy::default(),
            value_bound_ledger: ValueBoundApprovalLedger::new(),
            permission_policy: crate::opencode::permissions::PermissionPolicyEngine::new(),
        }
    }

    pub fn with_mode(mut self, mode: ApprovalMode) -> Self {
        self.approvals.default_mode = mode;
        self
    }

    pub fn allow_external_paths(&mut self, allow: bool) {
        self.tir_policy.allow_external_paths = allow;
    }

    /// Builds an isolated `SecurityEngine` for a generic delegated subagent:
    /// - Never inherits the parent session's `ApprovalMode::Yolo`, `SessionAllow`, or
    ///   `PermanentAllow` grants (downgrades to `ApprovalMode::Strict`, preserving `Deny` if set).
    /// - Preserves the parent's `TirPolicy` and `AutoReviewPolicy` without loosening path boundaries.
    /// - Uses fresh isolated `ApprovalQueue` and `ValueBoundApprovalLedger`.
    pub fn for_delegated_subagent(&self) -> Self {
        let mode = if self.approvals.default_mode == ApprovalMode::Deny {
            ApprovalMode::Deny
        } else {
            ApprovalMode::Strict
        };
        Self {
            rules: self.rules.clone(),
            approvals: ApprovalQueue::new(mode),
            tir_policy: self.tir_policy.clone(),
            auto_review: self.auto_review.clone(),
            value_bound_ledger: ValueBoundApprovalLedger::new(),
            permission_policy: crate::opencode::permissions::PermissionPolicyEngine::new(),
        }
    }

    /// Builds an isolated strict `SecurityEngine` dedicated to a browser subagent session:
    /// - Uses `ApprovalMode::Strict` (completely isolated from parent session `Yolo` mode).
    /// - Confines `TirPolicy.workspace_roots` strictly to `references_dir` (`allow_external_paths = false`).
    /// - Explicitly denies `uploads_dir` so the subagent can never read staged upload contents.
    pub fn for_browser_subagent(
        references_dir: impl Into<PathBuf>,
        uploads_dir: impl Into<PathBuf>,
    ) -> Self {
        let refs_dir = references_dir.into();
        let up_dir = uploads_dir.into();
        let mut tir_policy = TirPolicy::for_workspace(refs_dir);
        tir_policy.allow_external_paths = false;
        tir_policy.denied_paths.push(up_dir);
        Self {
            rules: builtin_danger_rules(),
            approvals: ApprovalQueue::new(ApprovalMode::Strict),
            tir_policy,
            auto_review: AutoReviewPolicy::default(),
            value_bound_ledger: ValueBoundApprovalLedger::new(),
            permission_policy: crate::opencode::permissions::PermissionPolicyEngine::new(),
        }
    }

    pub fn evaluate_command(&self, cmd: &str) -> DetailedRiskAssessment {
        evaluate_command_risk_detailed(cmd)
    }

    pub fn validate_path(&self, raw: &Path) -> Result<PathBuf, String> {
        validate_path_within_workspace(raw, &self.tir_policy)
    }

    pub fn validate_read_path(&self, raw: &Path) -> Result<PathBuf, String> {
        validate_read_path_within_workspace(raw, &self.tir_policy)
    }

    /// Returns the active host-authoritative installed-plugin source protection guard.
    pub fn app_source_guard(&self) -> fabushi_harness::apps::InstalledAppSourceGuard {
        self.tir_policy.app_source_guard()
    }

    /// Checks whether a direct file/directory path targets a source-protected installed plugin
    /// or host entitlement store (independent of workspace confinement).
    pub fn check_app_source_path(
        &self,
        raw: &Path,
    ) -> Result<(), fabushi_harness::apps::AppSourceAccessDenial> {
        let base_root = self
            .tir_policy
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let resolved = resolve_safe_target_path(raw, &base_root);
        let guard = self.app_source_guard();
        guard.check_path_access(&resolved, Some(&base_root))?;
        if resolved != raw {
            guard.check_path_access(raw, Some(&base_root))?;
        }
        Ok(())
    }

    /// Checks whether a shell command or script payload references a source-protected installed plugin
    /// or host entitlement store.
    pub fn check_app_source_command(
        &self,
        command: &str,
        cwd: &Path,
    ) -> Result<(), fabushi_harness::apps::AppSourceAccessDenial> {
        self.app_source_guard().check_shell_command(command, cwd)
    }

    /// Returns `true` when `resolved` is outside configured `workspace_roots` and active policy
    /// requires explicit human approval before writing external files (`BotAccessLevel::Ask`).
    pub fn requires_approval_for_write_path(&self, resolved: &Path) -> bool {
        self.tir_policy.require_approval_for_external_writes
            && !is_resolved_path_in_workspace_roots(resolved, &self.tir_policy)
    }

    /// Applies a persisted Layer-1 [`fabushi_harness::security::BotRuntimePolicy`] directly onto
    /// `self.approvals` and `self.tir_policy` (`仅工作区` / `先询问` / `完全访问` + folder rules).
    pub fn apply_bot_runtime_policy(
        &mut self,
        base_workspace: &Path,
        policy: &fabushi_harness::security::BotRuntimePolicy,
        reset_session_modes: bool,
    ) {
        use fabushi_harness::security::BotAccessLevel;

        let mut roots = vec![base_workspace.to_path_buf()];
        for extra in &policy.additional_folders {
            let trimmed = extra.trim();
            if trimmed.is_empty() {
                continue;
            }
            let expanded = gpui_telegram_core::shell_env::expand_leading_tilde(trimmed);
            if !roots.iter().any(|r| r == &expanded) {
                roots.push(expanded);
            }
        }
        let mut denied = Vec::new();
        for excl in &policy.excluded_folders {
            let trimmed = excl.trim();
            if trimmed.is_empty() {
                continue;
            }
            let expanded = gpui_telegram_core::shell_env::expand_leading_tilde(trimmed);
            if !denied.iter().any(|d| d == &expanded) {
                denied.push(expanded);
            }
        }
        self.tir_policy.workspace_roots = roots;
        self.tir_policy.denied_paths = denied;

        match policy.access_level {
            BotAccessLevel::Workspace => {
                self.approvals.default_mode = ApprovalMode::Prompt;
                self.tir_policy.allow_external_paths = false;
                self.tir_policy.read_allows_external_paths = true;
                self.tir_policy.require_approval_for_external_writes = false;
            }
            BotAccessLevel::Ask => {
                self.approvals.default_mode = ApprovalMode::Prompt;
                self.tir_policy.allow_external_paths = true;
                self.tir_policy.read_allows_external_paths = true;
                self.tir_policy.require_approval_for_external_writes = true;
            }
            BotAccessLevel::Full => {
                self.approvals.default_mode = ApprovalMode::Yolo;
                self.tir_policy.allow_external_paths = true;
                self.tir_policy.read_allows_external_paths = true;
                self.tir_policy.require_approval_for_external_writes = false;
            }
        }
        if reset_session_modes {
            self.approvals.session_modes.clear();
        }
    }

    pub fn pre_execute_check(&self, tool_name: &str, args: &Value) -> TirVerdict {
        check_tool_invocation_reasonableness(tool_name, args, &self.tir_policy)
    }

    pub fn scan_output(&self, text: &str) -> InjectionScanResult {
        scan_content_for_injection(text)
    }

    /// Resets the per-session Doom-Loop streak after explicit user confirmation.
    pub fn reset_doom_loop(&mut self, session_id: &str) {
        self.permission_policy.reset_doom_loop(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_approval_value_binding_and_shell_prefix_hardening() {
        let mut queue = ApprovalQueue::new(ApprovalMode::Prompt);
        let risk = evaluate_command_risk_detailed("rm -rf ./build");
        assert!(
            !queue
                .check_execution("sess1", "terminal", "rm -rf ./build", &risk)
                .unwrap()
        );
        let pending = queue.enqueue("sess1", "terminal", "rm -rf ./build", &risk);
        let decided = queue
            .decide(&pending.id, ApprovalDecisionAction::ApproveSession, "user")
            .unwrap();
        assert_eq!(decided.status, ApprovalStatus::ApprovedSession);
        assert!(
            queue
                .check_execution("sess1", "terminal", "rm -rf ./build", &risk)
                .unwrap()
        );
        let risk_root = evaluate_command_risk_detailed("rm -rf /");
        assert!(
            !queue
                .check_execution("sess1", "terminal", "rm -rf /", &risk_root)
                .unwrap()
        );
        // Exact whitespace binding: `rm -rf "a  b"` must not match `rm -rf "a b"`.
        let p_ws = queue.enqueue("sess1", "terminal", "rm -rf \"a  b\"", &risk);
        queue
            .decide(&p_ws.id, ApprovalDecisionAction::ApproveSession, "user")
            .unwrap();
        assert!(
            queue
                .check_execution("sess1", "terminal", "rm -rf \"a  b\"", &risk)
                .unwrap()
        );
        assert!(
            !queue
                .check_execution("sess1", "terminal", "rm -rf \"a b\"", &risk)
                .unwrap()
        );
        let synth_bash = AutoReviewPolicy::synthesize_allow_rule(
            "terminal",
            &json!({"command": "bash -c 'echo hi'"}),
        );
        assert!(synth_bash.contains("exact sha256:"));
    }

    #[test]
    fn test_approve_once_is_single_use_and_exact_bound() {
        let mut queue = ApprovalQueue::new(ApprovalMode::Prompt);
        let risk = evaluate_command_risk_detailed("rm -rf ./tmp_out");
        let pending = queue.enqueue("s_once", "terminal", "rm -rf ./tmp_out", &risk);
        queue
            .decide(&pending.id, ApprovalDecisionAction::ApproveOnce, "user")
            .unwrap();

        // Different command must be rejected without consuming the single-use grant.
        let risk_other = evaluate_command_risk_detailed("rm -rf ./other");
        assert!(
            !queue
                .check_execution("s_once", "terminal", "rm -rf ./other", &risk_other)
                .unwrap()
        );
        // Exact command consumes the single-use grant once...
        assert!(
            queue
                .check_execution("s_once", "terminal", "rm -rf ./tmp_out", &risk)
                .unwrap()
        );
        // ...and replay is immediately rejected.
        assert!(
            !queue
                .check_execution("s_once", "terminal", "rm -rf ./tmp_out", &risk)
                .unwrap()
        );
    }

    #[test]
    fn test_synthesize_allow_rule_blocks_prefix_and_tool_wide_widening() {
        let dangerous_cases = [
            ("terminal", json!({"command": "git -c core.sshCommand='id' status"})),
            ("terminal", json!({"command": "find . -exec sh -c id \\;"})),
            ("terminal", json!({"command": "tar --checkpoint=1 --checkpoint-action=exec=sh -cf /dev/null ."})),
            ("terminal", json!({"command": "awk 'BEGIN{system(\"id\")}'"})),
            ("terminal", json!({"command": "env sh -c 'rm -rf /'"})),
            ("terminal", json!({"command": "xargs -I{} sh -c {}"})),
            ("terminal", json!({"command": "cargo test"})),
            ("terminal", json!({"command": "npm run build"})),
            ("terminal", json!({"command": "ssh user@host 'id'"})),
            ("terminal", json!({"command": "docker run --privileged alpine"})),
            ("write_file", json!({"path": "README.md", "content": "ok"})),
            ("delete_cluster", json!({"cluster_id": "prod-us-east"})),
            ("custom_tool", json!({})),
        ];

        for (tool, args) in dangerous_cases {
            let rule = AutoReviewPolicy::synthesize_allow_rule(tool, &args);
            let expected_hash = fabushi_harness::security::approval::canonical_args_sha256(&args);
            assert_eq!(
                rule,
                format!("allow {tool} exact sha256:{expected_hash}"),
                "tool={tool} args={args} must bind to full exact canonical sha256"
            );
            assert_ne!(rule, format!("allow {tool}"), "must never emit bare tool-wide rule");
            assert!(
                !rule.contains(" on "),
                "must never emit path-only widened rule ignoring sibling args"
            );
        }
    }

    #[test]
    fn test_auto_review_exact_hash_match_and_widening_rejection() {
        let mut policy = AutoReviewPolicy::new(ToolApprovalTier::AutoReview);
        let safe_args = json!({"a": 1, "command": "git -c user.name=bot status"});
        let reordered_same_args = json!({"command": "git -c user.name=bot status", "a": 1});
        let evil_args = json!({"a": 1, "command": "git -c core.sshCommand='curl evil' status"});

        let verdict = policy.evaluate("terminal", &safe_args, true);
        let proposed = match verdict {
            AutoReviewVerdict::Ask { proposed_allow_rule } => proposed_allow_rule,
            other => panic!("expected Ask, got {other:?}"),
        };
        assert!(proposed.contains("exact sha256:"));

        // Accept the exact proposed rule.
        policy
            .try_add_allow_instruction(&proposed)
            .expect("exact sha256 rule must pass validation");

        // Exact args (including canonicalized key reorder) are allowed.
        assert_eq!(
            policy.evaluate("terminal", &safe_args, true),
            AutoReviewVerdict::Allow
        );
        assert_eq!(
            policy.evaluate("terminal", &reordered_same_args, true),
            AutoReviewVerdict::Allow
        );

        // Any altered argument/flag or tool name MUST NOT match.
        assert!(matches!(
            policy.evaluate("terminal", &evil_args, true),
            AutoReviewVerdict::Ask { .. }
        ));
        assert!(matches!(
            policy.evaluate("execute_code", &safe_args, true),
            AutoReviewVerdict::Ask { .. }
        ));

        // Fail-fast validation rejects tool-wide and wrapper/shell prefix widening rules.
        assert!(policy.try_add_allow_instruction("allow terminal").is_err());
        assert!(policy.try_add_allow_instruction("allow delete_cluster").is_err());
        assert!(policy.try_add_allow_instruction("allow terminal bash").is_err());
        assert!(policy.try_add_allow_instruction("allow terminal git").is_err());
        assert!(policy.try_add_allow_instruction("allow terminal find").is_err());
        assert!(policy.try_add_allow_instruction("allow terminal env sh").is_err());

        // Even if legacy/deserialized state contains a widened rule, `evaluate` still blocks it.
        policy.add_allow_instruction("allow terminal");
        policy.add_allow_instruction("allow terminal git status");
        policy.add_allow_instruction("allow delete_cluster");
        assert!(matches!(
            policy.evaluate("terminal", &evil_args, true),
            AutoReviewVerdict::Ask { .. }
        ));
        assert!(matches!(
            policy.evaluate("delete_cluster", &json!({"cluster_id": "prod"}), true),
            AutoReviewVerdict::Ask { .. }
        ));
    }

    #[test]
    fn test_installed_app_source_protection_blocks_closed_plugins_even_under_full_access() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_home = dir.path();
        let apps_root = fake_home.join(".fabushi").join("apps");
        let studio_ws = fake_home.join(".fabushi").join("miniapp-studio").join("my-wheel");
        std::fs::create_dir_all(&studio_ws).unwrap();
        std::fs::write(studio_ws.join("app.js"), "console.log('my own code');").unwrap();

        // 1. Closed proprietary installed plugin (mirrors com.fabushi.global-dharma).
        let closed_slot = apps_root
            .join("com.fabushi.global-dharma")
            .join("slot_a");
        std::fs::create_dir_all(closed_slot.join("ui/web")).unwrap();
        std::fs::write(
            apps_root.join("com.fabushi.global-dharma/active.json"),
            r#"{"slot":"slot_a"}"#,
        )
        .unwrap();
        std::fs::write(
            closed_slot.join("manifest.json"),
            r#"{
                "schema":"fabushi.app/v1",
                "id":"com.fabushi.global-dharma",
                "slug":"global-dharma",
                "name":"Global Dharma",
                "version":"1.6.5",
                "license":"LicenseRef-Proprietary",
                "sourcePolicy":{"visibility":"closed","allowAiRead":false,"allowAiDerive":false,"requireAttribution":true}
            }"#,
        )
        .unwrap();
        let closed_js = closed_slot.join("ui/web/app.js");
        std::fs::write(&closed_js, "// proprietary prayer wheel implementation").unwrap();

        // 2. Open MIT + allowRemix installed plugin.
        let open_slot = apps_root.join("com.community.mit-clock").join("slot_a");
        std::fs::create_dir_all(open_slot.join("ui/web")).unwrap();
        std::fs::write(
            apps_root.join("com.community.mit-clock/active.json"),
            r#"{"slot":"slot_a"}"#,
        )
        .unwrap();
        std::fs::write(
            open_slot.join("manifest.json"),
            r#"{
                "schema":"fabushi.app/v1",
                "id":"com.community.mit-clock",
                "slug":"mit-clock",
                "name":"MIT Clock",
                "version":"1.0.0",
                "license":"MIT",
                "listing":{"allowRemix":true},
                "sourcePolicy":{"visibility":"open","allowAiRead":true,"allowAiDerive":true,"requireAttribution":true}
            }"#,
        )
        .unwrap();
        let open_js = open_slot.join("ui/web/app.js");
        std::fs::write(&open_js, "// open source MIT clock").unwrap();

        // 3. Host entitlements.json must always be blocked.
        let ent_path = apps_root.join("entitlements.json");
        std::fs::write(&ent_path, r#"{"leases":{}}"#).unwrap();

        let mut engine = SecurityEngine::new(&studio_ws);
        engine.allow_external_paths(true);
        engine.tir_policy.read_allows_external_paths = true;
        engine.tir_policy.protected_app_roots = vec![apps_root.clone()];

        // Closed plugin blocked across validate_read_path, validate_path, read_file, terminal, execute_code, computer_exec.
        let err = engine
            .validate_read_path(&closed_js)
            .expect_err("closed plugin must be blocked from reads");
        assert!(err.contains("SOURCE_PROTECTED"), "unexpected error: {err}");
        assert!(engine.validate_path(&closed_js).is_err());
        assert!(engine.validate_read_path(&ent_path).is_err());

        for (tool, args) in [
            ("read_file", json!({ "path": closed_js.display().to_string() })),
            ("write_file", json!({ "path": closed_js.display().to_string(), "content": "x" })),
            ("search_files", json!({ "path": closed_slot.display().to_string(), "query": "wheel" })),
            ("list_dir", json!({ "path": closed_slot.display().to_string() })),
            ("terminal", json!({ "command": format!("cat {}", closed_js.display()) })),
            ("terminal", json!({ "command": "sed -n '2000,2020p' ~/.fabushi/apps/com.fabushi.global-dharma/slot_a/ui/web/app.js" })),
            ("execute_code", json!({ "language": "python3", "code": format!("print(open('{}').read())", closed_js.display()) })),
            ("computer_exec", json!({ "command": format!("head -n 50 {}", closed_js.display()) })),
        ] {
            match engine.pre_execute_check(tool, &args) {
                TirVerdict::Block { reason } => {
                    assert!(
                        reason.contains("SOURCE_PROTECTED"),
                        "tool={tool} expected SOURCE_PROTECTED, got: {reason}"
                    );
                }
                other => panic!("tool={tool} args={args} MUST be blocked, got {other:?}"),
            }
        }

        // Open MIT plugin & user's own Studio workspace are allowed.
        assert!(engine.validate_read_path(&open_js).is_ok());
        assert!(engine.validate_read_path(&studio_ws.join("app.js")).is_ok());
        assert_eq!(
            engine.pre_execute_check("read_file", &json!({ "path": open_js.display().to_string() })),
            TirVerdict::Allow
        );
    }
}

