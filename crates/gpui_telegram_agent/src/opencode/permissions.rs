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

/// Interactive reply decisions from the Permission Dock (`POST /permission-reply`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionReplyDecision {
    Once,
    Always,
    Reject,
}

impl PermissionReplyDecision {
    pub fn parse(raw: &str) -> Result<Self, PermissionError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "once" | "allow_once" | "approve_once" => Ok(Self::Once),
            "always" | "allow_always" | "approve_always" | "permanent" => Ok(Self::Always),
            "reject" | "deny" | "cancel" => Ok(Self::Reject),
            other => Err(PermissionError::InvalidReplyDecision {
                decision: other.to_string(),
            }),
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Reject => "reject",
        }
    }
}

/// Pending interactive prompt surfaced on the permission/form dock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingInteraction {
    Permission {
        request_id: String,
        action: String,
        resource: String,
        required: bool,
        can_save: bool,
        message: String,
    },
    Form {
        request_id: String,
        title: String,
        fields: Vec<String>,
    },
}

impl PendingInteraction {
    /// Returns `true` ONLY for non-required permission prompts; `required: true` permissions
    /// and all `PendingInteraction::Form` questions strictly return `false`.
    pub const fn eligible_for_auto_accept(&self) -> bool {
        match self {
            Self::Permission { required, .. } => !*required,
            Self::Form { .. } => false,
        }
    }
}

/// Request payload for replying to a pending permission prompt (`once` / `always` / `reject`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionReplyRequest {
    pub request_id: String,
    pub decision: PermissionReplyDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// Structured result of processing a permission reply, including any saved `fallback` rule
/// or `CorrectedError` inline guidance for rejections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionReplyOutcome {
    pub ok: bool,
    pub status: String,
    pub request_id: String,
    pub decision: PermissionReplyDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_fallback_rule: Option<PermissionRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_error: Option<CorrectedError>,
    pub decided_at_ms: i64,
}

/// Client-local `⇧⌘A` Auto-Accept configuration supporting a global default plus
/// independent per-project overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAcceptStore {
    pub global_default: bool,
    #[serde(default)]
    pub per_project: BTreeMap<String, bool>,
}

impl AutoAcceptStore {
    pub fn new(global_default: bool) -> Self {
        Self {
            global_default,
            per_project: BTreeMap::new(),
        }
    }

    pub fn set_global(&mut self, enabled: bool) {
        self.global_default = enabled;
    }

    pub fn set_project(&mut self, project_id: impl Into<String>, enabled: bool) {
        self.per_project.insert(project_id.into(), enabled);
    }

    pub fn clear_project_override(&mut self, project_id: &str) -> Option<bool> {
        self.per_project.remove(project_id)
    }

    pub fn toggle_project(&mut self, project_id: impl Into<String>) -> bool {
        let key = project_id.into();
        let next = !self.is_enabled(&key);
        self.per_project.insert(key, next);
        next
    }

    pub fn is_enabled(&self, project_id: &str) -> bool {
        self.per_project
            .get(project_id)
            .copied()
            .unwrap_or(self.global_default)
    }
}

/// Outcome of inspecting a tool invocation with [`DoomLoopDetector`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DoomLoopStatus {
    Ok {
        consecutive_count: usize,
    },
    PauseAndAsk {
        tool_name: String,
        normalized_input: String,
        consecutive_count: usize,
        required: bool,
        message: String,
    },
}

impl DoomLoopStatus {
    pub const fn is_paused(&self) -> bool {
        matches!(self, Self::PauseAndAsk { .. })
    }
}

/// Sliding consecutive-call Doom-Loop detector that pauses execution and asks the user
/// (`required: true`) after `threshold` (default `3`) identical tool calls in a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoomLoopDetector {
    threshold: usize,
    last_signature: Option<(String, String)>,
    consecutive_count: usize,
    total_pauses: usize,
}

impl Default for DoomLoopDetector {
    fn default() -> Self {
        Self::new(DOOM_LOOP_MAX_CONSECUTIVE)
    }
}

impl DoomLoopDetector {
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            last_signature: None,
            consecutive_count: 0,
            total_pauses: 0,
        }
    }

    pub const fn threshold(&self) -> usize {
        self.threshold
    }

    pub const fn consecutive_count(&self) -> usize {
        self.consecutive_count
    }

    pub const fn total_pauses(&self) -> usize {
        self.total_pauses
    }

    /// Records a tool call `(tool_name, input)`. Distinct calls reset the consecutive counter;
    /// hitting `threshold` (3) identical consecutive calls returns `DoomLoopStatus::PauseAndAsk`.
    pub fn record_call(&mut self, tool_name: &str, input: &Value) -> DoomLoopStatus {
        let normalized_tool = tool_name.trim().to_ascii_lowercase();
        let normalized_input = canonical_json_string(input);
        let sig = (normalized_tool.clone(), normalized_input.clone());

        if self.last_signature.as_ref() == Some(&sig) {
            self.consecutive_count += 1;
        } else {
            self.last_signature = Some(sig);
            self.consecutive_count = 1;
        }

        if self.consecutive_count >= self.threshold {
            self.total_pauses += 1;
            DoomLoopStatus::PauseAndAsk {
                tool_name: normalized_tool,
                normalized_input,
                consecutive_count: self.consecutive_count,
                required: true,
                message: format!(
                    "Doom-loop guard paused turn after {} consecutive identical calls to '{}'. Explicit user confirmation is required to continue.",
                    self.consecutive_count, tool_name
                ),
            }
        } else {
            DoomLoopStatus::Ok {
                consecutive_count: self.consecutive_count,
            }
        }
    }

    /// Resets the repetition streak after the user explicitly approves continuing or edits guidance.
    pub fn reset(&mut self) {
        self.last_signature = None;
        self.consecutive_count = 0;
    }
}

/// Produces a deterministic JSON string with recursively sorted object keys so semantically
/// identical tool inputs with different key order still trigger Doom-Loop detection.
pub fn canonical_json_string(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
            let mut out = String::from("{");
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let encoded_k = serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\""));
                out.push_str(&encoded_k);
                out.push(':');
                out.push_str(&canonical_json_string(v));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json_string(item));
            }
            out.push(']');
            out
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| value.to_string()),
    }
}

/// Stateful per-engine permission policy coordinator uniting layered `override` rules
/// (`defaults -> agent -> session`), saved `fallback` approvals, `AutoAcceptStore`,
/// reply audit history, and per-session `DoomLoopDetector` instances.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionPolicyEngine {
    pub default_overrides: Vec<PermissionRule>,
    pub agent_overrides: Vec<PermissionRule>,
    pub session_overrides: HashMap<String, Vec<PermissionRule>>,
    pub fallback_rules: Vec<PermissionRule>,
    pub session_fallbacks: HashMap<String, Vec<PermissionRule>>,
    pub auto_accept: AutoAcceptStore,
    pub reply_history: Vec<PermissionReplyOutcome>,
    pub doom_loops: HashMap<String, DoomLoopDetector>,
}

impl Default for PermissionPolicyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PermissionPolicyEngine {
    pub fn new() -> Self {
        Self {
            default_overrides: default_safety_rules(),
            agent_overrides: Vec::new(),
            session_overrides: HashMap::new(),
            fallback_rules: Vec::new(),
            session_fallbacks: HashMap::new(),
            auto_accept: AutoAcceptStore::default(),
            reply_history: Vec::new(),
            doom_loops: HashMap::new(),
        }
    }

    pub fn set_agent_overrides(&mut self, rules: Vec<PermissionRule>) {
        self.agent_overrides = rules;
    }

    pub fn add_session_override(&mut self, session_id: impl Into<String>, rule: PermissionRule) {
        self.session_overrides
            .entry(session_id.into())
            .or_default()
            .push(rule);
    }

    pub fn add_fallback_rule(&mut self, rule: PermissionRule) {
        self.fallback_rules.push(rule);
    }

    pub fn add_session_fallback(&mut self, session_id: impl Into<String>, rule: PermissionRule) {
        self.session_fallbacks
            .entry(session_id.into())
            .or_default()
            .push(rule);
    }

    /// Evaluates `(action, resource)` for a given `session_id`, composing
    /// `default_overrides -> agent_overrides -> session_overrides` as overrides and
    /// `fallback_rules -> session_fallbacks` as saved fallback approvals.
    pub fn evaluate_for_session(
        &self,
        session_id: &str,
        action: &str,
        resource: &str,
        opts: EvaluateOptions,
    ) -> PermissionEvaluation {
        let sess_ov = self
            .session_overrides
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let overrides = compose_override_layers(&[
            self.default_overrides.as_slice(),
            self.agent_overrides.as_slice(),
            sess_ov,
        ]);

        let sess_fb = self
            .session_fallbacks
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let fallbacks = compose_override_layers(&[self.fallback_rules.as_slice(), sess_fb]);

        evaluate_permission_policy(action, resource, &overrides, &fallbacks, opts)
    }

    /// Evaluates `(action, resource)` using the active project's `AutoAcceptStore` setting.
    pub fn evaluate_for_project(
        &self,
        project_id: &str,
        session_id: &str,
        action: &str,
        resource: &str,
        required: bool,
    ) -> PermissionEvaluation {
        let opts = EvaluateOptions {
            required,
            auto_accept: self.auto_accept.is_enabled(project_id),
            ignores_case: true,
            is_form_or_question: is_form_or_question_action(action),
        };
        self.evaluate_for_session(session_id, action, resource, opts)
    }

    /// Applies an interactive permission reply (`once`, `always`, `reject` with optional inline
    /// guidance). `always` persists a `fallback` allow rule (site-scoped automatically for web
    /// URLs) without mutating explicit `override` deny rules.
    pub fn apply_reply(
        &mut self,
        session_id: &str,
        req: PermissionReplyRequest,
    ) -> PermissionReplyOutcome {
        let now_ms = Utc::now().timestamp_millis();
        let mut saved_fallback_rule = None;
        let mut correction_error = None;

        let status = match req.decision {
            PermissionReplyDecision::Once => "approved_once".to_string(),
            PermissionReplyDecision::Always => {
                if let (Some(action), Some(raw_pattern)) = (&req.action, &req.pattern) {
                    let pattern = if matches!(
                        action.to_ascii_lowercase().as_str(),
                        "webfetch" | "web_fetch" | "browser_navigate" | "browser_open"
                    ) && (raw_pattern.starts_with("http://")
                        || raw_pattern.starts_with("https://"))
                    {
                        site_scoped_url_pattern(raw_pattern)
                            .unwrap_or_else(|_| raw_pattern.clone())
                    } else {
                        raw_pattern.clone()
                    };
                    let rule = PermissionRule::allow(action.clone(), pattern)
                        .with_reason(format!("Saved fallback approval from {}", req.request_id));
                    self.add_session_fallback(session_id.to_string(), rule.clone());
                    saved_fallback_rule = Some(rule);
                }
                "approved_always".to_string()
            }
            PermissionReplyDecision::Reject => {
                if let Some(guidance) = req
                    .guidance
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    correction_error = Some(CorrectedError {
                        request_id: req.request_id.clone(),
                        guidance: guidance.to_string(),
                        action: req.action.clone(),
                        pattern: req.pattern.clone(),
                    });
                }
                "rejected".to_string()
            }
        };

        let outcome = PermissionReplyOutcome {
            ok: true,
            status,
            request_id: req.request_id,
            decision: req.decision,
            saved_fallback_rule,
            guidance: req.guidance,
            correction_error,
            decided_at_ms: now_ms,
        };
        self.reply_history.push(outcome.clone());
        outcome
    }

    /// Records a tool call into the per-session [`DoomLoopDetector`].
    pub fn record_tool_call(
        &mut self,
        session_id: &str,
        tool_name: &str,
        input: &Value,
    ) -> DoomLoopStatus {
        self.doom_loops
            .entry(session_id.to_string())
            .or_default()
            .record_call(tool_name, input)
    }

    /// Resets the per-session [`DoomLoopDetector`] after explicit user confirmation.
    pub fn reset_doom_loop(&mut self, session_id: &str) {
        if let Some(det) = self.doom_loops.get_mut(session_id) {
            det.reset();
        }
    }
}
