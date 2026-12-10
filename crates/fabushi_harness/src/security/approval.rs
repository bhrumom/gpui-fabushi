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

/// Shells, interpreters, and command wrappers that can execute arbitrary sub-commands and
/// therefore must never receive a first-token `AllowSession` generalization rule.
pub const FORBIDDEN_PREFIX_BINARIES: &[&str] = &[
    "sh",
    "bash",
    "rbash",
    "zsh",
    "dash",
    "ash",
    "ksh",
    "mksh",
    "csh",
    "tcsh",
    "fish",
    "busybox",
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
    "python",
    "python3",
    "node",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "lua",
    "expect",
    "tclsh",
    "osascript",
    "env",
    "sudo",
    "doas",
    "su",
    "xargs",
    "eval",
    "exec",
    "source",
    ".",
    "command",
    "builtin",
    "nohup",
    "timeout",
    "time",
    "nice",
    "ionice",
    "setsid",
    "stdbuf",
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
    "--config",
    "--config-env",
    "--paginate",
    "--no-index",
    "--upload-pack",
    "--receive-pack",
];

const DANGEROUS_READONLY_FILE_FLAGS: &[&str] = &[
    "--files-from",
    "--files0-from",
    "--magic-file",
    "--from-file",
];

const SHELL_METACHAR_SEQS: &[&str] = &[";", "|", "&", ">", "<", "`", "$(", "${", "\n", "\r", "\0"];

const MAX_SANITIZE_JSON_DEPTH: usize = 128;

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
    let mut hasher = Sha256::new();
    hash_canonical_json(args, &mut hasher);
    hex::encode(hasher.finalize())
}

/// Streams canonical sorted-key JSON directly into `hasher` using an explicit heap stack
/// (producing byte-identical hashes to `serde_json::to_vec(&canonicalize_json(args))` without
/// risking stack overflow on deeply nested adversarial inputs).
fn hash_canonical_json(root: &Value, hasher: &mut Sha256) {
    enum Frame<'a> {
        Val(&'a Value),
        Raw(&'static [u8]),
        JsonStr(&'a str),
    }

    let mut stack: Vec<Frame<'_>> = vec![Frame::Val(root)];
    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Raw(bytes) => hasher.update(bytes),
            Frame::JsonStr(s) => {
                if let Ok(encoded) = serde_json::to_vec(s) {
                    hasher.update(&encoded);
                }
            }
            Frame::Val(Value::Object(map)) => {
                let sorted: Vec<(&String, &Value)> = {
                    let btree: BTreeMap<&String, &Value> = map.iter().collect();
                    btree.into_iter().collect()
                };
                stack.push(Frame::Raw(b"}"));
                for (idx, (k, v)) in sorted.into_iter().enumerate().rev() {
                    stack.push(Frame::Val(v));
                    stack.push(Frame::Raw(b":"));
                    stack.push(Frame::JsonStr(k));
                    if idx > 0 {
                        stack.push(Frame::Raw(b","));
                    }
                }
                stack.push(Frame::Raw(b"{"));
            }
            Frame::Val(Value::Array(items)) => {
                stack.push(Frame::Raw(b"]"));
                for (idx, item) in items.iter().enumerate().rev() {
                    stack.push(Frame::Val(item));
                    if idx > 0 {
                        stack.push(Frame::Raw(b","));
                    }
                }
                stack.push(Frame::Raw(b"["));
            }
            Frame::Val(primitive) => {
                if let Ok(encoded) = serde_json::to_vec(primitive) {
                    hasher.update(&encoded);
                }
            }
        }
    }
}

fn normalized_ascii_alnum_eq(a: &str, b: &str) -> bool {
    let ia = a
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase());
    let ib = b
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase());
    ia.eq(ib)
}

fn is_untrusted_trust_field(key: &str) -> bool {
    UNTRUSTED_ARG_TRUST_FIELDS
        .iter()
        .any(|forbidden| normalized_ascii_alnum_eq(key, forbidden))
}

/// Zero-allocation read-only scan returning `true` iff [`sanitize_tool_arguments`] would
/// strip any untrusted trust-claim field or prune a subtree exceeding `MAX_SANITIZE_JSON_DEPTH`.
pub fn tool_arguments_need_sanitization(args: &Value) -> bool {
    value_needs_sanitization_rec(args, 0)
}

fn value_needs_sanitization_rec(value: &Value, depth: usize) -> bool {
    if depth >= MAX_SANITIZE_JSON_DEPTH {
        return true;
    }
    match value {
        Value::Object(map) => map.iter().any(|(key, val)| {
            is_untrusted_trust_field(key) || value_needs_sanitization_rec(val, depth + 1)
        }),
        Value::Array(items) => items
            .iter()
            .any(|item| value_needs_sanitization_rec(item, depth + 1)),
        _ => false,
    }
}

/// Recursively removes all trust-claim fields from untrusted LLM tool arguments.
///
/// Prunes subtrees exceeding `MAX_SANITIZE_JSON_DEPTH` fail-closed so adversarial nesting
/// can neither overflow the call stack nor smuggle uninspected trust fields.
pub fn sanitize_tool_arguments(args: &Value) -> SanitizedArguments {
    let mut stripped = Vec::new();
    let cleaned = sanitize_value_rec(args, "", 0, &mut stripped);
    SanitizedArguments {
        value: cleaned,
        stripped_fields: stripped,
    }
}

fn sanitize_value_rec(
    value: &Value,
    path_prefix: &str,
    depth: usize,
    stripped: &mut Vec<String>,
) -> Value {
    if depth >= MAX_SANITIZE_JSON_DEPTH {
        let label = if path_prefix.is_empty() {
            "<max_depth_pruned>".to_string()
        } else {
            format!("{path_prefix}.<max_depth_pruned>")
        };
        stripped.push(label);
        return Value::Null;
    }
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
                    clean.insert(
                        key.clone(),
                        sanitize_value_rec(val, &full_path, depth + 1, stripped),
                    );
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
                    sanitize_value_rec(item, &elem_path, depth + 1, stripped)
                })
                .collect();
            Value::Array(cleaned)
        }
        other => other.clone(),
    }
}

/// Returns `true` if the leading token of `command` is a shell environment assignment (`KEY=VAL`).
fn has_leading_env_assignment(command: &str) -> bool {
    let Some(first) = command.split_whitespace().next() else {
        return false;
    };
    let trimmed = first.trim_matches(|c| c == '"' || c == '\'');
    trimmed.contains('=')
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
    if clean.contains('=') {
        return true;
    }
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
    if let Some(seq) = SHELL_METACHAR_SEQS
        .iter()
        .copied()
        .find(|seq| command.contains(seq))
    {
        return Some(seq);
    }
    if command.chars().any(char::is_control) {
        return Some("<control>");
    }
    None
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
    if trimmed.is_empty()
        || find_shell_metachar(trimmed).is_some()
        || has_leading_env_assignment(trimmed)
    {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(binary) = extract_command_binary(trimmed) else {
        return false;
    };
    if SAFE_READONLY_INFO_CMDS.contains(&binary.as_str()) {
        if binary == "date" && has_dangerous_date_flags(&tokens[1..]) {
            return false;
        }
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

fn has_dangerous_date_flags(args: &[&str]) -> bool {
    for raw in args {
        let lower = raw
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if lower == "-f"
            || lower.starts_with("-f")
            || lower == "--file"
            || lower.starts_with("--file=")
            || lower == "-s"
            || lower.starts_with("-s")
            || lower == "--set"
            || lower.starts_with("--set=")
        {
            return true;
        }
    }
    false
}

fn has_dangerous_git_flags(args: &[&str]) -> bool {
    for raw in args {
        let lower = raw
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if lower == "-c" || lower.starts_with("-c") {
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

fn is_dangerous_readonly_file_flag(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    if DANGEROUS_READONLY_FILE_FLAGS
        .iter()
        .any(|flag| lower == *flag || lower.starts_with(&format!("{flag}=")))
    {
        return true;
    }
    // Block short flags that read paths/magic files or dereference symlinks (-f, -m, -F, -L).
    if lower == "-f"
        || lower.starts_with("-f")
        || lower == "-m"
        || lower.starts_with("-m")
        || (!tok.starts_with("--") && tok.contains('L'))
    {
        return true;
    }
    // Block any `--opt=value` carrying a path separator, tilde, or parent traversal.
    if let Some((_, val)) = tok.split_once('=') {
        if val.contains('/') || val.contains('\\') || val.starts_with('~') || val.contains("..") {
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
            if is_dangerous_readonly_file_flag(tok) {
                return false;
            }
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
        if candidate.is_absolute() {
            let Ok(resolved) = std::fs::canonicalize(candidate) else {
                return false;
            };
            if !canonical_roots
                .iter()
                .any(|root| resolved.starts_with(root))
            {
                return false;
            }
        } else {
            // Relative path must exist under at least one allowed root, and EVERY allowed root
            // containing that relative path (or symlink) must canonicalize inside allowed_roots.
            let mut matched_any = false;
            for root in &canonical_roots {
                let joined = root.join(candidate);
                if std::fs::symlink_metadata(&joined).is_ok() {
                    let Ok(resolved) = std::fs::canonicalize(&joined) else {
                        return false;
                    };
                    if !canonical_roots.iter().any(|r| resolved.starts_with(r)) {
                        return false;
                    }
                    matched_any = true;
                }
            }
            if !matched_any {
                return false;
            }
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
        let slot = inner.single_use_approvals.entry(key).or_insert(0);
        *slot = slot.saturating_add(1);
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
    /// binaries without shell metacharacters or leading environment assignments.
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
        if has_leading_env_assignment(trimmed) {
            let head = trimmed.split_whitespace().next().unwrap_or(trimmed);
            return Err(ApprovalPolicyError::ShellPrefixGeneralizationForbidden {
                binary: head.to_string(),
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

            // 4. Non-shell session prefix approval (re-verified for no metacharacters, no env prefix, non-shell).
            if find_shell_metachar(cmd).is_none() && !has_leading_env_assignment(cmd) {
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
#[path = "approval_tests.rs"]
mod tests;
