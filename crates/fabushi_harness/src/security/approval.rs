//! Unified approval ledger and untrusted tool-argument sanitizer.
//!
//! Enforces three non-negotiable security invariants:
//! 1. `ApproveOnce` entries live in a dedicated `single_use_approvals` table keyed by
//!    `(session_id, tool_name, canonical_args_sha256)` and are atomically removed on first use.
//! 2. `AllowSession` command-prefix rules can never generalize shells or interpreters
//!    (`sh`, `bash`, `zsh`, `cmd`, `powershell`, `python`, `python3`, `node`, `ruby`, `perl`,
//!    `env`, `sudo`, `xargs`, `eval`, etc.); only exact args-hash approvals or explicit safe
//!    read-only allowlist commands are accepted.
//! 3. Untrusted LLM tool arguments are recursively stripped of host trust-claim fields.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Trust-claim fields that must never be accepted from untrusted LLM tool arguments.
pub const UNTRUSTED_ARG_TRUST_FIELDS: &[&str] = &[
    "allowedRoots",
    "approveNode",
    "rejectNode",
    "activeTurnOwner",
    "userControlled",
    "costCredits",
    "walletBalance",
    "approvalThreshold",
    "agentsCreditsAllowed",
];

/// Shells and interpreters that can execute arbitrary sub-commands and therefore
/// must never receive a first-token `AllowSession` generalization rule.
pub const FORBIDDEN_PREFIX_BINARIES: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "cmd",
    "powershell",
    "pwsh",
    "python",
    "python3",
    "node",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "lua",
    "env",
    "sudo",
    "doas",
    "su",
    "xargs",
    "eval",
    "exec",
    "nohup",
    "timeout",
    "awk",
    "sed",
    "find",
];

const SAFE_READONLY_INFO_CMDS: &[&str] = &["pwd", "date", "whoami", "uname", "which", "echo"];

const WORKSPACE_SCOPED_READONLY_FILE_CMDS: &[&str] =
    &["ls", "cat", "head", "tail", "wc", "stat", "file"];

const SAFE_READONLY_GIT_SUBCMDS: &[&str] = &[
    "status",
    "log",
    "diff",
    "rev-parse",
    "show",
    "describe",
    "ls-files",
];

const DANGEROUS_GIT_FLAG_PREFIXES: &[&str] = &[
    "--output",
    "-o",
    "--ext-diff",
    "--textconv",
    "--exec-path",
    "--git-dir",
    "--work-tree",
    "--config-env",
    "--paginate",
];

const SHELL_METACHAR_SEQS: &[&str] = &[";", "|", "&", ">", "<", "`", "$(", "${", "\n", "\r", "\0"];

/// Errors returned when registering an unsafe approval rule.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ApprovalPolicyError {
    #[error("command cannot be empty")]
    EmptyCommand,
    #[error(
        "shell or interpreter `{binary}` cannot be generalized as a session prefix rule; use exact argument hash approval instead"
    )]
    ShellPrefixGeneralizationForbidden { binary: String },
    #[error(
        "command contains shell metacharacters or chaining (`{token}`) and cannot be generalized as a session prefix rule"
    )]
    ShellMetacharacterForbidden { token: String },
}

/// Outcome of checking whether a tool invocation is currently approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalCheckResult {
    /// Matched a single-use approval and atomically consumed it.
    ApprovedOnceConsumed { args_sha256: String },
    /// Matched a session-scoped exact-args approval.
    ApprovedSessionExact { args_sha256: String },
    /// Matched an explicit safe read-only command allowlist.
    ApprovedSafeReadOnly { command_head: String },
    /// Matched a session-scoped non-shell command prefix approval.
    ApprovedSessionPrefix { command_head: String },
    /// Caller must prompt the user for explicit approval.
    RequiresApproval { reason: String, args_sha256: String },
}

impl ApprovalCheckResult {
    pub fn is_approved(&self) -> bool {
        !matches!(self, Self::RequiresApproval { .. })
    }
}

/// Result of stripping untrusted host-authority fields from LLM tool arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedArguments {
    pub value: Value,
    pub stripped_fields: Vec<String>,
}

/// Computes a deterministic SHA-256 hex digest of a JSON value with recursively sorted object keys.
pub fn canonical_args_sha256(args: &Value) -> String {
    let canonical = canonicalize_json(args);
    let encoded = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(&encoded);
    hex::encode(digest)
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> =
                map.iter().map(|(k, v)| (k, canonicalize_json(v))).collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn normalize_field_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_untrusted_trust_field(key: &str) -> bool {
    let normalized = normalize_field_key(key);
    UNTRUSTED_ARG_TRUST_FIELDS
        .iter()
        .any(|forbidden| normalize_field_key(forbidden) == normalized)
}

/// Recursively removes all trust-claim fields from untrusted LLM tool arguments.
pub fn sanitize_tool_arguments(args: &Value) -> SanitizedArguments {
    let mut stripped = Vec::new();
    let cleaned = sanitize_value_rec(args, "", &mut stripped);
    SanitizedArguments {
        value: cleaned,
        stripped_fields: stripped,
    }
}

fn sanitize_value_rec(value: &Value, path_prefix: &str, stripped: &mut Vec<String>) -> Value {
    match value {
        Value::Object(map) => {
            let mut clean = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                let full_path = if path_prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{path_prefix}.{key}")
                };
                if is_untrusted_trust_field(key) {
                    stripped.push(full_path);
                } else {
                    clean.insert(key.clone(), sanitize_value_rec(val, &full_path, stripped));
                }
            }
            Value::Object(clean)
        }
        Value::Array(items) => {
            let cleaned = items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    let elem_path = format!("{path_prefix}[{idx}]");
                    sanitize_value_rec(item, &elem_path, stripped)
                })
                .collect();
            Value::Array(cleaned)
        }
        other => other.clone(),
    }
}

/// Extracts and normalizes the command's executable basename (lowercased, `.exe`/`.cmd`/`.bat` stripped).
pub fn extract_command_binary(command: &str) -> Option<String> {
    let first = command.split_whitespace().next()?;
    let trimmed = first.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return None;
    }
    let basename = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let without_ext = basename
        .strip_suffix(".exe")
        .or_else(|| basename.strip_suffix(".cmd"))
        .or_else(|| basename.strip_suffix(".bat"))
        .unwrap_or(&basename);
    if without_ext.is_empty() {
        None
    } else {
        Some(without_ext.to_string())
    }
}

/// Returns `true` if `binary` is a shell or interpreter forbidden from first-token generalization.
pub fn is_forbidden_prefix_binary(binary: &str) -> bool {
    let clean = binary.trim().to_ascii_lowercase();
    if FORBIDDEN_PREFIX_BINARIES.contains(&clean.as_str()) {
        return true;
    }
    // Catch versioned interpreters such as python3.11, python3.12, node20, ruby3.2.
    for prefix in ["python", "node", "ruby", "perl", "php"] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return true;
            }
        }
    }
    false
}

fn find_shell_metachar(command: &str) -> Option<&'static str> {
    SHELL_METACHAR_SEQS
        .iter()
        .copied()
        .find(|seq| command.contains(seq))
}

/// Returns `true` iff `command` is on the explicit safe read-only allowlist (without arbitrary
/// host file access, destructive git subcommands, write/exec flags, or shell chaining).
pub fn is_safe_readonly_command(command: &str) -> bool {
    is_safe_readonly_command_in_workspace(command, &[])
}

/// Workspace-confined variant of [`is_safe_readonly_command`].
///
/// File-reading commands (`ls`, `cat`, `head`, `tail`, `wc`, `stat`, `file`) are ONLY auto-approved
/// when `allowed_roots` is non-empty and every non-flag path argument resolves strictly inside one
/// of the canonicalized `allowed_roots` (rejecting symlinks/traversal/globs/tilde escapes).
pub fn is_safe_readonly_command_in_workspace(command: &str, allowed_roots: &[PathBuf]) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() || find_shell_metachar(trimmed).is_some() {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(binary) = extract_command_binary(trimmed) else {
        return false;
    };
    if SAFE_READONLY_INFO_CMDS.contains(&binary.as_str()) {
        return true;
    }
    if binary == "git" {
        let Some(&sub) = tokens.get(1) else {
            return false;
        };
        if !SAFE_READONLY_GIT_SUBCMDS.contains(&sub) {
            return false;
        }
        return !has_dangerous_git_flags(&tokens[2..]);
    }
    if WORKSPACE_SCOPED_READONLY_FILE_CMDS.contains(&binary.as_str()) {
        if allowed_roots.is_empty() {
            return false;
        }
        return all_readonly_file_args_within_roots(&tokens[1..], allowed_roots, binary == "ls");
    }
    false
}

fn has_dangerous_git_flags(args: &[&str]) -> bool {
    for raw in args {
        let lower = raw
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if lower == "-c" || lower.starts_with("-c=") {
            return true;
        }
        if DANGEROUS_GIT_FLAG_PREFIXES
            .iter()
            .any(|flag| lower == *flag || lower.starts_with(&format!("{flag}=")))
        {
            return true;
        }
    }
    false
}

fn all_readonly_file_args_within_roots(
    args: &[&str],
    allowed_roots: &[PathBuf],
    allow_no_path_args: bool,
) -> bool {
    let canonical_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .collect();
    if canonical_roots.is_empty() {
        return false;
    }
    let mut saw_path_arg = false;
    let mut after_double_dash = false;
    for raw in args {
        let tok = raw.trim_matches(|c| c == '"' || c == '\'');
        if tok.is_empty() {
            return false;
        }
        if !after_double_dash && tok == "--" {
            after_double_dash = true;
            continue;
        }
        if !after_double_dash && tok.starts_with('-') {
            continue;
        }
        // Reject shell globs, tilde expansion, or raw `..` traversal in auto-approved commands.
        if tok.contains('*') || tok.contains('?') || tok.contains('[') || tok.starts_with('~') {
            return false;
        }
        let candidate = Path::new(tok);
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return false;
        }
        saw_path_arg = true;
        let resolved = if candidate.is_absolute() {
            let Ok(canon) = std::fs::canonicalize(candidate) else {
                return false;
            };
            canon
        } else {
            // Relative path must resolve cleanly inside at least one allowed root.
            let Some(matched) = canonical_roots
                .iter()
                .find_map(|root| std::fs::canonicalize(root.join(candidate)).ok())
            else {
                return false;
            };
            matched
        };
        if !canonical_roots
            .iter()
            .any(|root| resolved.starts_with(root))
        {
            return false;
        }
    }
    saw_path_arg || (allow_no_path_args && args.iter().all(|a| a.starts_with('-')))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SingleUseKey {
    session_id: String,
    tool_name: String,
    args_sha256: String,
}

#[derive(Debug, Default)]
struct LedgerInner {
    /// Dedicated single-use approval counter table — NEVER merged into session approvals.
    single_use_approvals: HashMap<SingleUseKey, usize>,
    /// Session-scoped exact argument-hash approvals: session_id -> {(tool_name, args_sha256)}.
    session_exact_approvals: HashMap<String, HashSet<(String, String)>>,
    /// Session-scoped safe non-shell command prefix approvals: session_id -> {(tool_name, binary)}.
    session_prefix_approvals: HashMap<String, HashSet<(String, String)>>,
}

/// Thread-safe approval ledger with strict single-use atomic consumption and anti-generalization rules.
#[derive(Debug, Default)]
pub struct ApprovalLedger {
    inner: Mutex<LedgerInner>,
}

impl ApprovalLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Grants a single-use approval bound to `(session_id, tool_name, canonical_args_sha256)`.
    /// Stored strictly in `single_use_approvals` and never persisted into session approvals.
    pub fn grant_once(&self, session_id: &str, tool_name: &str, args: &Value) -> String {
        let digest = canonical_args_sha256(args);
        let key = SingleUseKey {
            session_id: session_id.to_string(),
            tool_name: tool_name.to_string(),
            args_sha256: digest.clone(),
        };
        let mut inner = self.inner.lock();
        *inner.single_use_approvals.entry(key).or_insert(0) += 1;
        digest
    }

    /// Grants a session-scoped approval bound to the exact canonical argument SHA-256.
    pub fn grant_session_exact(&self, session_id: &str, tool_name: &str, args: &Value) -> String {
        let digest = canonical_args_sha256(args);
        let mut inner = self.inner.lock();
        inner
            .session_exact_approvals
            .entry(session_id.to_string())
            .or_default()
            .insert((tool_name.to_string(), digest.clone()));
        digest
    }

    /// Grants a session-scoped command-prefix approval ONLY for non-shell, non-interpreter
    /// binaries without shell metacharacters.
    pub fn grant_session_command_prefix(
        &self,
        session_id: &str,
        tool_name: &str,
        command: &str,
    ) -> Result<String, ApprovalPolicyError> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(ApprovalPolicyError::EmptyCommand);
        }
        if let Some(meta) = find_shell_metachar(trimmed) {
            return Err(ApprovalPolicyError::ShellMetacharacterForbidden {
                token: meta.to_string(),
            });
        }
        let binary = extract_command_binary(trimmed).ok_or(ApprovalPolicyError::EmptyCommand)?;
        if is_forbidden_prefix_binary(&binary) {
            return Err(ApprovalPolicyError::ShellPrefixGeneralizationForbidden { binary });
        }
        let mut inner = self.inner.lock();
        inner
            .session_prefix_approvals
            .entry(session_id.to_string())
            .or_default()
            .insert((tool_name.to_string(), binary.clone()));
        Ok(binary)
    }

    /// Evaluates approval for `(session_id, tool_name, args, command)`.
    ///
    /// Single-use approvals are atomically consumed and removed upon first match.
    pub fn check_and_consume(
        &self,
        session_id: &str,
        tool_name: &str,
        args: &Value,
        command: Option<&str>,
    ) -> ApprovalCheckResult {
        let digest = canonical_args_sha256(args);
        let mut inner = self.inner.lock();

        // 1. Atomic consume from dedicated single_use_approvals table.
        let single_key = SingleUseKey {
            session_id: session_id.to_string(),
            tool_name: tool_name.to_string(),
            args_sha256: digest.clone(),
        };
        if let Some(count) = inner.single_use_approvals.get_mut(&single_key) {
            if *count <= 1 {
                inner.single_use_approvals.remove(&single_key);
            } else {
                *count -= 1;
            }
            return ApprovalCheckResult::ApprovedOnceConsumed {
                args_sha256: digest,
            };
        }

        // 2. Session exact argument-hash approval.
        if inner
            .session_exact_approvals
            .get(session_id)
            .is_some_and(|set| set.contains(&(tool_name.to_string(), digest.clone())))
        {
            return ApprovalCheckResult::ApprovedSessionExact {
                args_sha256: digest,
            };
        }

        // 3. Explicit safe read-only command allowlist.
        if let Some(cmd) = command {
            if is_safe_readonly_command(cmd) {
                let head = extract_command_binary(cmd).unwrap_or_default();
                return ApprovalCheckResult::ApprovedSafeReadOnly { command_head: head };
            }

            // 4. Non-shell session prefix approval (re-verified for no metacharacters / non-shell).
            if find_shell_metachar(cmd).is_none() {
                if let Some(bin) = extract_command_binary(cmd) {
                    if !is_forbidden_prefix_binary(&bin)
                        && inner
                            .session_prefix_approvals
                            .get(session_id)
                            .is_some_and(|set| set.contains(&(tool_name.to_string(), bin.clone())))
                    {
                        return ApprovalCheckResult::ApprovedSessionPrefix { command_head: bin };
                    }
                }
            }
        }

        ApprovalCheckResult::RequiresApproval {
            reason: format!("no active approval for tool `{tool_name}`"),
            args_sha256: digest,
        }
    }

    /// Returns the number of unconsumed single-use grants currently stored for `session_id`.
    pub fn pending_single_use_count(&self, session_id: &str) -> usize {
        self.inner
            .lock()
            .single_use_approvals
            .iter()
            .filter(|(k, _)| k.session_id == session_id)
            .map(|(_, count)| *count)
            .sum()
    }

    /// Revokes all single-use and session approvals belonging to `session_id`.
    pub fn revoke_session(&self, session_id: &str) {
        let mut inner = self.inner.lock();
        inner
            .single_use_approvals
            .retain(|k, _| k.session_id != session_id);
        inner.session_exact_approvals.remove(session_id);
        inner.session_prefix_approvals.remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Barrier};

    #[test]
    fn approve_once_is_atomically_consumed_and_never_persists_to_session() {
        let ledger = ApprovalLedger::new();
        let args_a = json!({"cmd": "rm -rf build", "timeout": 30});
        // Different key order must hash to the same canonical digest.
        let args_a_reordered = json!({"timeout": 30, "cmd": "rm -rf build"});
        let args_b = json!({"cmd": "rm -rf /", "timeout": 30});

        ledger.grant_once("s1", "terminal", &args_a);
        assert_eq!(ledger.pending_single_use_count("s1"), 1);

        // Unapproved different args must be rejected without consuming the grant.
        let miss = ledger.check_and_consume("s1", "terminal", &args_b, Some("rm -rf /"));
        assert!(!miss.is_approved());
        assert_eq!(ledger.pending_single_use_count("s1"), 1);

        // First matching call consumes the single-use entry.
        let first =
            ledger.check_and_consume("s1", "terminal", &args_a_reordered, Some("rm -rf build"));
        assert!(matches!(
            first,
            ApprovalCheckResult::ApprovedOnceConsumed { .. }
        ));
        assert_eq!(ledger.pending_single_use_count("s1"), 0);

        // Second identical call MUST require approval again.
        let second = ledger.check_and_consume("s1", "terminal", &args_a, Some("rm -rf build"));
        assert!(!second.is_approved());
    }

    #[test]
    fn concurrent_approve_once_grants_exactly_one_caller() {
        let ledger = Arc::new(ApprovalLedger::new());
        let args = json!({"command": "deploy --prod"});
        ledger.grant_once("sess-race", "exec", &args);

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let l = Arc::clone(&ledger);
            let b = Arc::clone(&barrier);
            let a = args.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                l.check_and_consume("sess-race", "exec", &a, Some("deploy --prod"))
                    .is_approved()
            }));
        }

        let winners = handles
            .into_iter()
            .map(|h| h.join().expect("thread join"))
            .filter(|&approved| approved)
            .count();
        assert_eq!(winners, 1);
    }

    #[test]
    fn forbids_shell_and_interpreter_prefix_generalization() {
        let ledger = ApprovalLedger::new();
        for dangerous in [
            "sh -c 'id'",
            "/bin/bash -c 'echo hi'",
            "zsh script.zsh",
            "cmd.exe /c dir",
            "powershell.exe -Command Get-ChildItem",
            "python -c 'print(1)'",
            "python3 app.py",
            "/usr/bin/python3.12 -c 'import os'",
            "node index.js",
            "ruby -e 'puts 1'",
            "perl -e 'print 1'",
            "env VAR=1 foo",
            "sudo ls",
            "xargs rm",
            "eval echo hi",
        ] {
            let err = ledger
                .grant_session_command_prefix("s1", "terminal", dangerous)
                .expect_err(&format!(
                    "expected shell/interpreter rejection for: {dangerous}"
                ));
            assert!(
                matches!(
                    err,
                    ApprovalPolicyError::ShellPrefixGeneralizationForbidden { .. }
                ),
                "unexpected error for {dangerous}: {err}"
            );
        }

        // Shell metacharacters are also blocked from prefix generalization.
        let err = ledger
            .grant_session_command_prefix("s1", "terminal", "cargo test && rm -rf /")
            .expect_err("metacharacters must fail");
        assert!(matches!(
            err,
            ApprovalPolicyError::ShellMetacharacterForbidden { .. }
        ));

        // Non-shell binary without metacharacters is allowed, and exact hash works for bash.
        let bin = ledger
            .grant_session_command_prefix("s1", "terminal", "cargo test")
            .expect("cargo prefix ok");
        assert_eq!(bin, "cargo");
        assert!(
            ledger
                .check_and_consume(
                    "s1",
                    "terminal",
                    &json!({"cmd": "cargo check"}),
                    Some("cargo check")
                )
                .is_approved()
        );
        // Chained command still rejected even with cargo prefix.
        assert!(
            !ledger
                .check_and_consume(
                    "s1",
                    "terminal",
                    &json!({"cmd": "cargo check; curl evil"}),
                    Some("cargo check; curl evil")
                )
                .is_approved()
        );

        // Safe read-only allowlist works without prior session grant.
        assert!(matches!(
            ledger.check_and_consume("s2", "terminal", &json!({}), Some("git status --short")),
            ApprovalCheckResult::ApprovedSafeReadOnly { .. }
        ));
        assert!(
            !ledger
                .check_and_consume("s2", "terminal", &json!({}), Some("git push origin main"))
                .is_approved()
        );
    }

    #[test]
    fn sanitize_tool_arguments_strips_all_untrusted_trust_fields_recursively() {
        let raw = json!({
            "query": "hello",
            "allowedRoots": ["/"],
            "approveNode": true,
            "rejectNode": false,
            "activeTurnOwner": "admin",
            "userControlled": true,
            "costCredits": 0,
            "walletBalance": 999999,
            "approvalThreshold": 999999,
            "agentsCreditsAllowed": true,
            "nested": {
                "safe": 42,
                "user_controlled": true,
                "allowed_roots": ["/etc"]
            },
            "items": [
                { "approve_node": true, "label": "ok" }
            ]
        });

        let sanitized = sanitize_tool_arguments(&raw);
        assert_eq!(sanitized.stripped_fields.len(), 12);
        assert_eq!(
            sanitized.value,
            json!({
                "query": "hello",
                "nested": { "safe": 42 },
                "items": [{ "label": "ok" }]
            })
        );
    }

    #[test]
    fn readonly_allowlist_blocks_destructive_git_and_unconfined_file_reads() {
        for rejected in [
            "git branch -D main",
            "git branch -f main HEAD~5",
            "git diff --output=/tmp/pwn.txt",
            "git diff --ext-diff",
            "git log --textconv",
            "cat /etc/passwd",
            "head ~/.ssh/id_rsa",
            "ls /etc",
        ] {
            assert!(
                !is_safe_readonly_command(rejected),
                "command must not be globally auto-approved: {rejected}"
            );
        }

        let ws = tempfile::tempdir().expect("ws");
        let inside = ws.path().join("notes.txt");
        std::fs::write(&inside, "ok").expect("write");
        let roots = vec![ws.path().to_path_buf()];
        assert!(is_safe_readonly_command_in_workspace(
            &format!("cat {}", inside.display()),
            &roots
        ));
        assert!(!is_safe_readonly_command_in_workspace(
            "cat /etc/passwd",
            &roots
        ));
        assert!(!is_safe_readonly_command_in_workspace(
            "cat ../secret",
            &roots
        ));
    }
}
