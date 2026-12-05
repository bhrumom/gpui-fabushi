//! Declarative composable `override`/`fallback` wildcard permission algebra,
//! cross-OS path/env/URL guards, non-bypassable `required: true` + `Form`/`Question`
//! auto-accept floor, reject-with-inline-guidance, and 3x Doom-Loop detector (`OC-F23`).

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Actions whose resource strings represent filesystem paths and therefore default to
/// cross-OS case-insensitive matching (`ignores_case = true`) and slash normalization.
pub const PATH_ACTIONS: &[&str] = &["external_directory", "read", "edit", "write", "patch"];

/// Maximum consecutive identical tool calls allowed before the Doom-Loop detector pauses
/// execution and asks the user for explicit confirmation (`required = true`).
pub const DOOM_LOOP_MAX_CONSECUTIVE: usize = 3;

/// Effect of a single permission rule or policy evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffect {
    Allow,
    Ask,
    Deny,
}

impl PermissionEffect {
    pub fn parse(raw: &str) -> Result<Self, PermissionError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "ask" | "prompt" => Ok(Self::Ask),
            "deny" | "block" => Ok(Self::Deny),
            other => Err(PermissionError::InvalidEffect {
                effect: other.to_string(),
            }),
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Which rule layer decided a permission evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchedSource {
    Default,
    Override,
    Fallback,
}

/// Declarative wildcard permission rule matching `(action, pattern) -> effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub action: String,
    #[serde(alias = "resource")]
    pub pattern: String,
    #[serde(alias = "decision")]
    pub effect: PermissionEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PermissionRule {
    pub fn new(
        action: impl Into<String>,
        pattern: impl Into<String>,
        effect: PermissionEffect,
    ) -> Self {
        Self {
            action: action.into(),
            pattern: pattern.into(),
            effect,
            reason: None,
        }
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn allow(action: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self::new(action, pattern, PermissionEffect::Allow)
    }

    pub fn ask(action: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self::new(action, pattern, PermissionEffect::Ask)
    }

    pub fn deny(action: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self::new(action, pattern, PermissionEffect::Deny)
    }
}

/// Typed errors for permission rule parsing, policy violations, and user rejection guidance.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PermissionError {
    #[error("Invalid permission effect '{effect}'; expected allow, ask, or deny")]
    InvalidEffect { effect: String },

    #[error("Invalid permission reply decision '{decision}'; expected once, always, or reject")]
    InvalidReplyDecision { decision: String },

    #[error("Permission rule already exists for action '{action}' and pattern '{pattern}'")]
    AlreadyExistsError { action: String, pattern: String },

    #[error("Permission request '{request_id}' not found")]
    NotFoundError { request_id: String },

    #[error("Invalid URL for site-scoped permission pattern: {reason}")]
    InvalidSiteUrl { reason: String },

    #[error("Action '{action}' on '{resource}' was denied by policy: {reason}")]
    Denied {
        action: String,
        resource: String,
        reason: String,
    },
}

/// Structured correction error emitted when a user rejects a permission request with
/// inline guidance so the model adjusts its plan instead of blindly retrying.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("User rejected tool call '{request_id}' with guidance: {guidance}")]
pub struct CorrectedError {
    pub request_id: String,
    pub guidance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

/// Evaluation knobs controlling `required: true` floors, `⇧⌘A` auto-accept,
/// interactive `Pending::Form`/`Question` immunity, and cross-OS case matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluateOptions {
    /// Policy-flagged non-bypassable confirmation requirement (`required: true`).
    /// Auto-Accept NEVER approves requests where `required == true`.
    #[serde(default)]
    pub required: bool,
    /// Client-local `⇧⌘A` Auto-Accept toggle for the active project.
    #[serde(default)]
    pub auto_accept: bool,
    /// Case-insensitive wildcard matching across macOS, Windows, and paired machines.
    #[serde(default = "default_true")]
    pub ignores_case: bool,
    /// Marks interactive `Pending::Form` / `Question` prompts which NEVER auto-accept.
    #[serde(default)]
    pub is_form_or_question: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for EvaluateOptions {
    fn default() -> Self {
        Self {
            required: false,
            auto_accept: false,
            ignores_case: true,
            is_form_or_question: false,
        }
    }
}

/// Full structured outcome of evaluating a `(action, resource)` pair against
/// composable `override` and `fallback` wildcard rulesets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionEvaluation {
    pub action: String,
    pub resource: String,
    /// Raw policy verdict before client-local auto-accept is applied.
    pub decision: PermissionEffect,
    /// Final effective verdict after checking `auto_accept` against the `required`/Form floor.
    pub effective: PermissionEffect,
    pub auto_accepted: bool,
    pub blocked_auto_accept: bool,
    pub required: bool,
    pub matched_source: MatchedSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<PermissionRule>,
    pub explanation: String,
}

/// Returns `true` when `action` is a filesystem path action (`external_directory`, `read`, `edit`, `write`, `patch`).
pub fn is_path_action(action: &str) -> bool {
    let lower = action.trim().to_ascii_lowercase();
    PATH_ACTIONS.iter().any(|candidate| *candidate == lower)
}

/// Returns `true` when `action` represents an interactive `Pending::Form` or `Question` request
/// that must NEVER be auto-accepted by `⇧⌘A`.
pub fn is_form_or_question_action(action: &str) -> bool {
    matches!(
        action.trim().to_ascii_lowercase().as_str(),
        "question" | "form" | "pending_form" | "elicitation"
    )
}

/// Wildcard glob matcher supporting `*`, `?`, and `[abc]` / `[!abc]` character classes,
/// with cross-OS path separator normalization (`\` -> `/`) and optional `ignores_case`.
pub fn wildcard_matches(pattern: &str, value: &str, ignores_case: bool) -> bool {
    let norm_pat = pattern.replace('\\', "/");
    let norm_val = value.replace('\\', "/");
    let (p_chars, v_chars): (Vec<char>, Vec<char>) = if ignores_case {
        (
            norm_pat.to_lowercase().chars().collect(),
            norm_val.to_lowercase().chars().collect(),
        )
    } else {
        (norm_pat.chars().collect(), norm_val.chars().collect())
    };
    wildcard_match_slice(&p_chars, &v_chars)
}

fn wildcard_match_slice(pat: &[char], val: &[char]) -> bool {
    let mut pi = 0usize;
    let mut vi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_vi = 0usize;

    while vi < val.len() {
        if pi < pat.len() {
            match pat[pi] {
                '*' => {
                    star_pi = Some(pi);
                    star_vi = vi;
                    pi += 1;
                    continue;
                }
                '?' => {
                    pi += 1;
                    vi += 1;
                    continue;
                }
                '[' => {
                    if let Some((matched, next_pi)) = match_char_class(pat, pi, val[vi]) {
                        if matched {
                            pi = next_pi;
                            vi += 1;
                            continue;
                        }
                    } else if pat[pi] == val[vi] {
                        pi += 1;
                        vi += 1;
                        continue;
                    }
                }
                ch if ch == val[vi] => {
                    pi += 1;
                    vi += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(sp) = star_pi {
            star_vi += 1;
            vi = star_vi;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}

fn match_char_class(pat: &[char], open_idx: usize, ch: char) -> Option<(bool, usize)> {
    let mut idx = open_idx + 1;
    if idx >= pat.len() {
        return None;
    }
    let negated = pat[idx] == '!' || pat[idx] == '^';
    if negated {
        idx += 1;
    }
    let start = idx;
    let mut matched = false;
    while idx < pat.len() {
        if pat[idx] == ']' && idx > start {
            return Some((if negated { !matched } else { matched }, idx + 1));
        }
        if idx + 2 < pat.len() && pat[idx + 1] == '-' && pat[idx + 2] != ']' {
            let lo = pat[idx];
            let hi = pat[idx + 2];
            if lo <= ch && ch <= hi {
                matched = true;
            }
            idx += 3;
        } else {
            if pat[idx] == ch {
                matched = true;
            }
            idx += 1;
        }
    }
    None
}

/// Evaluates `(action, resource)` using OpenCode's composable `override` + `fallback` algebra:
/// 1. `override_rules` (defaults -> agent -> session) are evaluated **last-match-wins**.
/// 2. `fallback_rules` (saved "Always" approvals) are evaluated ONLY when `override_rules`
///    leave the verdict as `Ask` — fallback NEVER overrides explicit `Deny` or `Allow`.
/// 3. Client-local `auto_accept` converts `Ask -> Allow` ONLY when `required == false` AND
///    the request is NOT a `Pending::Form` / `Question`.
pub fn evaluate_permission_policy(
    action: &str,
    resource: &str,
    override_rules: &[PermissionRule],
    fallback_rules: &[PermissionRule],
    opts: EvaluateOptions,
) -> PermissionEvaluation {
    let ignores_case = opts.ignores_case || is_path_action(action);
    let mut decision = PermissionEffect::Ask;
    let mut matched_source = MatchedSource::Default;
    let mut matched_rule: Option<PermissionRule> = None;

    for rule in override_rules {
        if wildcard_matches(&rule.action, action, ignores_case)
            && wildcard_matches(&rule.pattern, resource, ignores_case)
        {
            decision = rule.effect;
            matched_source = MatchedSource::Override;
            matched_rule = Some(rule.clone());
        }
    }

    if decision == PermissionEffect::Ask {
        for rule in fallback_rules {
            if wildcard_matches(&rule.action, action, ignores_case)
                && wildcard_matches(&rule.pattern, resource, ignores_case)
            {
                decision = rule.effect;
                matched_source = MatchedSource::Fallback;
                matched_rule = Some(rule.clone());
            }
        }
    }

    let non_bypassable =
        opts.required || opts.is_form_or_question || is_form_or_question_action(action);
    let mut effective = decision;
    let mut auto_accepted = false;
    let mut blocked_auto_accept = false;

    if decision == PermissionEffect::Ask && opts.auto_accept {
        if non_bypassable {
            effective = PermissionEffect::Ask;
            blocked_auto_accept = true;
        } else {
            effective = PermissionEffect::Allow;
            auto_accepted = true;
        }
    }

    let explanation = if blocked_auto_accept {
        format!(
            "Auto-accept blocked by non-bypassable floor (required={}, form_or_question={}) for '{}' on '{}'",
            opts.required,
            opts.is_form_or_question || is_form_or_question_action(action),
            action,
            resource
        )
    } else if auto_accepted {
        format!(
            "Routine 'ask' permission auto-accepted by project Auto-Accept for '{}' on '{}'",
            action, resource
        )
    } else if let Some(rule) = &matched_rule {
        rule.reason.clone().unwrap_or_else(|| {
            format!(
                "Matched {:?} rule ({}:{}) -> {}",
                matched_source,
                rule.action,
                rule.pattern,
                decision.as_str()
            )
        })
    } else {
        format!(
            "No explicit rule matched '{}' on '{}'; defaulting to ask",
            action, resource
        )
    };

    PermissionEvaluation {
        action: action.to_string(),
        resource: resource.to_string(),
        decision,
        effective,
        auto_accepted,
        blocked_auto_accept,
        required: non_bypassable,
        matched_source,
        matched_rule,
        explanation,
    }
}

/// Composes multiple override layers in precedence order (`defaults -> agent -> session`)
/// for last-match-wins evaluation.
pub fn compose_override_layers(layers: &[&[PermissionRule]]) -> Vec<PermissionRule> {
    let total = layers.iter().map(|layer| layer.len()).sum();
    let mut combined = Vec::with_capacity(total);
    for layer in layers {
        combined.extend(layer.iter().cloned());
    }
    combined
}

/// Built-in default safety override rules protecting `.env*` secrets and `external_directory`
/// accesses across case-insensitive and case-sensitive filesystems.
pub fn default_safety_rules() -> Vec<PermissionRule> {
    vec![
        PermissionRule::ask("external_directory", "*")
            .with_reason("Access outside the active workspace directory requires explicit approval"),
        PermissionRule::ask("read", "*.env*")
            .with_reason("Reading .env secret files requires explicit approval"),
        PermissionRule::ask("edit", "*.env*")
            .with_reason("Editing .env secret files requires explicit approval"),
        PermissionRule::ask("write", "*.env*")
            .with_reason("Writing .env secret files requires explicit approval"),
        PermissionRule::ask("patch", "*.env*")
            .with_reason("Patching .env secret files requires explicit approval"),
        PermissionRule::allow("read", "*.env.example")
            .with_reason("Non-secret example env template is safe to read"),
        PermissionRule::allow("read", "*.env.sample")
            .with_reason("Non-secret sample env template is safe to read"),
    ]
}

/// Returns `true` if `path` refers to a `.env` secret file (case-insensitive across OSes,
/// catching `.env`, `.ENV`, `.Env`, `config/.EnV.local`, `.env.production`), excluding
/// benign `.env.example` / `.env.sample` / `.env.template` templates.
pub fn is_env_secret_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let file_name = normalized
        .rsplit('/')
        .next()
        .unwrap_or(&normalized)
        .to_ascii_lowercase();
    if matches!(
        file_name.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    ) {
        return false;
    }
    file_name == ".env"
        || file_name.starts_with(".env.")
        || wildcard_matches("*.env*", &normalized, true)
}

/// Returns `true` if `target` resolves outside `workspace_root` (checking both lexical `..`
/// traversal and canonicalized symlink ancestors so non-existent escape paths are caught too).
pub fn is_external_directory(target: &Path, workspace_root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(workspace_root)
        .unwrap_or_else(|_| lexical_normalize(workspace_root));
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        canon_root.join(target)
    };
    let lexical = lexical_normalize(&joined);
    let resolved = resolve_with_existing_ancestor(&lexical);
    !(resolved == canon_root || resolved.starts_with(&canon_root))
}

fn lexical_normalize(path: &Path) -> PathBuf {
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

fn resolve_with_existing_ancestor(lexical: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(lexical) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cur = lexical;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    lexical.to_path_buf()
}

/// Converts a web URL into a site-scoped wildcard pattern (`https://host[:port]/*`) for
/// "Allow always" web fetch / browser grants, rejecting credentialed or non-HTTP(S) URLs.
pub fn site_scoped_url_pattern(raw_url: &str) -> Result<String, PermissionError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(PermissionError::InvalidSiteUrl {
            reason: "URL must not be empty".into(),
        });
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(PermissionError::InvalidSiteUrl {
            reason: "URL must include scheme (http:// or https://)".into(),
        });
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(PermissionError::InvalidSiteUrl {
            reason: format!("Unsupported URL scheme '{scheme}'; only http/https allowed"),
        });
    }
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return Err(PermissionError::InvalidSiteUrl {
            reason: "URL is missing host authority".into(),
        });
    }
    if authority.contains('@') {
        return Err(PermissionError::InvalidSiteUrl {
            reason: "Credentialed URLs are forbidden in site-scoped permission rules".into(),
        });
    }
    let host_port = authority.to_ascii_lowercase();
    if host_port.contains('*') || host_port.contains('?') || host_port.chars().any(char::is_whitespace) {
        return Err(PermissionError::InvalidSiteUrl {
            reason: "Host contains invalid wildcard or whitespace characters".into(),
        });
    }
    Ok(format!("{scheme}://{host_port}/*"))
}

mod engine;
pub use engine::*;
