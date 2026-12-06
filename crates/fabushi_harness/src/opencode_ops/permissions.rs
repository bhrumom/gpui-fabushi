//! Declarative composable `override`/`fallback` wildcard permission algebra,
//! cross-OS path/env/URL guards, non-bypassable `required: true` + `Form`/`Question`
//! auto-accept floor, reject-with-inline-guidance, and 3x Doom-Loop detector (`OC-F23`).

use super::{lexical_normalize_path, resolve_with_existing_ancestor};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use thiserror::Error;

pub const PATH_ACTIONS: &[&str] = &["external_directory", "read", "edit", "write", "patch"];
pub const DOOM_LOOP_MAX_CONSECUTIVE: usize = 3;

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
            other => Err(PermissionError::InvalidEffect { effect: other.to_string() }),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchedSource {
    Default,
    Override,
    Fallback,
}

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
    pub fn new(action: impl Into<String>, pattern: impl Into<String>, effect: PermissionEffect) -> Self {
        Self { action: action.into(), pattern: pattern.into(), effect, reason: None }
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
    Denied { action: String, resource: String, reason: String },
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluateOptions {
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub auto_accept: bool,
    #[serde(default = "default_true")]
    pub ignores_case: bool,
    #[serde(default)]
    pub is_form_or_question: bool,
}

const fn default_true() -> bool { true }

impl Default for EvaluateOptions {
    fn default() -> Self {
        Self { required: false, auto_accept: false, ignores_case: true, is_form_or_question: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionEvaluation {
    pub action: String,
    pub resource: String,
    pub decision: PermissionEffect,
    pub effective: PermissionEffect,
    pub auto_accepted: bool,
    pub blocked_auto_accept: bool,
    pub required: bool,
    pub matched_source: MatchedSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<PermissionRule>,
    pub explanation: String,
}

pub fn is_path_action(action: &str) -> bool {
    let lower = action.trim().to_ascii_lowercase();
    PATH_ACTIONS.iter().any(|candidate| *candidate == lower)
}

pub fn is_form_or_question_action(action: &str) -> bool {
    matches!(
        action.trim().to_ascii_lowercase().as_str(),
        "question" | "form" | "pending_form" | "elicitation"
    )
}

/// Wildcard glob matcher (`*`, `?`, `[abc]`/`[!abc]`) with slash normalization & optional case-folding.
pub fn wildcard_matches(pattern: &str, value: &str, ignores_case: bool) -> bool {
    let (norm_pat, norm_val) = (pattern.replace('\\', "/"), value.replace('\\', "/"));
    let (p_chars, v_chars): (Vec<char>, Vec<char>) = if ignores_case {
        (norm_pat.to_lowercase().chars().collect(), norm_val.to_lowercase().chars().collect())
    } else {
        (norm_pat.chars().collect(), norm_val.chars().collect())
    };
    wildcard_match_slice(&p_chars, &v_chars)
}

fn wildcard_match_slice(pat: &[char], val: &[char]) -> bool {
    let (mut pi, mut vi, mut star_pi, mut star_vi) = (0usize, 0usize, None, 0usize);
    while vi < val.len() {
        if pi < pat.len() {
            match pat[pi] {
                '*' => { star_pi = Some(pi); star_vi = vi; pi += 1; continue; }
                '?' => { pi += 1; vi += 1; continue; }
                '[' => {
                    if let Some((matched, next_pi)) = match_char_class(pat, pi, val[vi]) {
                        if matched { pi = next_pi; vi += 1; continue; }
                    } else if pat[pi] == val[vi] {
                        pi += 1; vi += 1; continue;
                    }
                }
                ch if ch == val[vi] => { pi += 1; vi += 1; continue; }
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
    if negated { idx += 1; }
    let (start, mut matched) = (idx, false);
    while idx < pat.len() {
        if pat[idx] == ']' && idx > start {
            return Some((if negated { !matched } else { matched }, idx + 1));
        }
        if idx + 2 < pat.len() && pat[idx + 1] == '-' && pat[idx + 2] != ']' {
            if pat[idx] <= ch && ch <= pat[idx + 2] { matched = true; }
            idx += 3;
        } else {
            if pat[idx] == ch { matched = true; }
            idx += 1;
        }
    }
    None
}

fn match_last_rule<'a>(
    rules: &'a [PermissionRule],
    action: &str,
    resource: &str,
    ignores_case: bool,
) -> Option<&'a PermissionRule> {
    rules.iter().rev().find(|r| {
        wildcard_matches(&r.action, action, ignores_case)
            && wildcard_matches(&r.pattern, resource, ignores_case)
    })
}

pub fn evaluate_permission_policy(
    action: &str,
    resource: &str,
    override_rules: &[PermissionRule],
    fallback_rules: &[PermissionRule],
    opts: EvaluateOptions,
) -> PermissionEvaluation {
    let ignores_case = opts.ignores_case || is_path_action(action);
    let (mut decision, mut matched_source, mut matched_rule) =
        match match_last_rule(override_rules, action, resource, ignores_case) {
            Some(r) => (r.effect, MatchedSource::Override, Some(r.clone())),
            None => (PermissionEffect::Ask, MatchedSource::Default, None),
        };
    if decision == PermissionEffect::Ask {
        if let Some(r) = match_last_rule(fallback_rules, action, resource, ignores_case) {
            decision = r.effect;
            matched_source = MatchedSource::Fallback;
            matched_rule = Some(r.clone());
        }
    }
    let non_bypassable =
        opts.required || opts.is_form_or_question || is_form_or_question_action(action);
    let (effective, auto_accepted, blocked_auto_accept) =
        if decision == PermissionEffect::Ask && opts.auto_accept {
            if non_bypassable { (PermissionEffect::Ask, false, true) }
            else { (PermissionEffect::Allow, true, false) }
        } else {
            (decision, false, false)
        };
    let explanation = if blocked_auto_accept {
        format!(
            "Auto-accept blocked by non-bypassable floor (required={}, form_or_question={}) for '{}' on '{}'",
            opts.required,
            opts.is_form_or_question || is_form_or_question_action(action),
            action,
            resource
        )
    } else if auto_accepted {
        format!("Routine 'ask' permission auto-accepted by project Auto-Accept for '{action}' on '{resource}'")
    } else if let Some(rule) = &matched_rule {
        rule.reason.clone().unwrap_or_else(|| {
            format!("Matched {matched_source:?} rule ({}:{}) -> {}", rule.action, rule.pattern, decision.as_str())
        })
    } else {
        format!("No explicit rule matched '{action}' on '{resource}'; defaulting to ask")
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

pub fn compose_override_layers(layers: &[&[PermissionRule]]) -> Vec<PermissionRule> {
    let mut combined = Vec::with_capacity(layers.iter().map(|l| l.len()).sum());
    for layer in layers {
        combined.extend(layer.iter().cloned());
    }
    combined
}

pub fn default_safety_rules() -> Vec<PermissionRule> {
    let mut rules = vec![PermissionRule::ask("external_directory", "*").with_reason(
        "Access outside the active workspace directory requires explicit approval",
    )];
    for (act, verb) in [("read", "Reading"), ("edit", "Editing"), ("write", "Writing"), ("patch", "Patching")] {
        rules.push(PermissionRule::ask(act, "*.env*")
            .with_reason(format!("{verb} .env secret files requires explicit approval")));
    }
    rules.push(PermissionRule::allow("read", "*.env.example").with_reason("Non-secret example env template is safe to read"));
    rules.push(PermissionRule::allow("read", "*.env.sample").with_reason("Non-secret sample env template is safe to read"));
    rules
}

pub fn is_env_secret_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized).to_ascii_lowercase();
    if matches!(file_name.as_str(), ".env.example" | ".env.sample" | ".env.template") {
        return false;
    }
    file_name == ".env" || file_name.starts_with(".env.") || wildcard_matches("*.env*", &normalized, true)
}

pub fn is_external_directory(target: &Path, workspace_root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(workspace_root)
        .unwrap_or_else(|_| lexical_normalize_path(workspace_root));
    let joined = if target.is_absolute() { target.to_path_buf() } else { canon_root.join(target) };
    let resolved = resolve_with_existing_ancestor(&lexical_normalize_path(&joined));
    !(resolved == canon_root || resolved.starts_with(&canon_root))
}

pub fn site_scoped_url_pattern(raw_url: &str) -> Result<String, PermissionError> {
    let err = |reason: String| PermissionError::InvalidSiteUrl { reason };
    let trimmed = raw_url.trim();
    if trimmed.is_empty() { return Err(err("URL must not be empty".into())); }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(err("URL must include scheme (http:// or https://)".into()));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(err(format!("Unsupported URL scheme '{scheme}'; only http/https allowed")));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() { return Err(err("URL is missing host authority".into())); }
    if authority.contains('@') {
        return Err(err("Credentialed URLs are forbidden in site-scoped permission rules".into()));
    }
    let host_port = authority.to_ascii_lowercase();
    if host_port.contains('*') || host_port.contains('?') || host_port.chars().any(char::is_whitespace) {
        return Err(err("Host contains invalid wildcard or whitespace characters".into()));
    }
    Ok(format!("{scheme}://{host_port}/*"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionReplyDecision { Once, Always, Reject }

impl PermissionReplyDecision {
    pub fn parse(raw: &str) -> Result<Self, PermissionError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "once" | "allow_once" | "approve_once" => Ok(Self::Once),
            "always" | "allow_always" | "approve_always" | "permanent" => Ok(Self::Always),
            "reject" | "deny" | "cancel" => Ok(Self::Reject),
            other => Err(PermissionError::InvalidReplyDecision { decision: other.to_string() }),
        }
    }
    pub const fn as_str(&self) -> &'static str {
        match self { Self::Once => "once", Self::Always => "always", Self::Reject => "reject" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingInteraction {
    Permission { request_id: String, action: String, resource: String, required: bool, can_save: bool, message: String },
    Form { request_id: String, title: String, fields: Vec<String> },
}

impl PendingInteraction {
    pub const fn eligible_for_auto_accept(&self) -> bool {
        match self { Self::Permission { required, .. } => !*required, Self::Form { .. } => false }
    }
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAcceptStore {
    pub global_default: bool,
    #[serde(default)]
    pub per_project: BTreeMap<String, bool>,
}

impl AutoAcceptStore {
    pub fn new(global_default: bool) -> Self { Self { global_default, per_project: BTreeMap::new() } }
    pub fn set_project(&mut self, project_id: impl Into<String>, enabled: bool) {
        self.per_project.insert(project_id.into(), enabled);
    }
    pub fn is_enabled(&self, project_id: &str) -> bool {
        self.per_project.get(project_id).copied().unwrap_or(self.global_default)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DoomLoopStatus {
    Ok { consecutive_count: usize },
    PauseAndAsk { tool_name: String, normalized_input: String, consecutive_count: usize, required: bool, message: String },
}

impl DoomLoopStatus {
    pub const fn is_paused(&self) -> bool { matches!(self, Self::PauseAndAsk { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoomLoopDetector {
    threshold: usize,
    last_signature: Option<(String, String)>,
    consecutive_count: usize,
    total_pauses: usize,
}

impl Default for DoomLoopDetector {
    fn default() -> Self { Self::new(DOOM_LOOP_MAX_CONSECUTIVE) }
}

impl DoomLoopDetector {
    pub fn new(threshold: usize) -> Self {
        Self { threshold: threshold.max(1), last_signature: None, consecutive_count: 0, total_pauses: 0 }
    }
    pub const fn threshold(&self) -> usize { self.threshold }
    pub const fn consecutive_count(&self) -> usize { self.consecutive_count }
    pub const fn total_pauses(&self) -> usize { self.total_pauses }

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
            DoomLoopStatus::Ok { consecutive_count: self.consecutive_count }
        }
    }

    pub fn reset(&mut self) { self.last_signature = None; self.consecutive_count = 0; }
}

pub fn canonical_json_string(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\"")),
                        canonical_json_string(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_string).collect();
            format!("[{}]", parts.join(","))
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| value.to_string()),
    }
}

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
    fn default() -> Self { Self::new() }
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

    pub fn add_session_fallback(&mut self, session_id: impl Into<String>, rule: PermissionRule) {
        self.session_fallbacks.entry(session_id.into()).or_default().push(rule);
    }

    pub fn evaluate_for_session(
        &self,
        session_id: &str,
        action: &str,
        resource: &str,
        opts: EvaluateOptions,
    ) -> PermissionEvaluation {
        let sess_ov = self.session_overrides.get(session_id).map(Vec::as_slice).unwrap_or(&[]);
        let overrides = compose_override_layers(&[&self.default_overrides, &self.agent_overrides, sess_ov]);
        let sess_fb = self.session_fallbacks.get(session_id).map(Vec::as_slice).unwrap_or(&[]);
        let fallbacks = compose_override_layers(&[&self.fallback_rules, sess_fb]);
        evaluate_permission_policy(action, resource, &overrides, &fallbacks, opts)
    }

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

    pub fn apply_reply(&mut self, session_id: &str, req: PermissionReplyRequest) -> PermissionReplyOutcome {
        let (mut saved_fallback_rule, mut correction_error) = (None, None);
        let status = match req.decision {
            PermissionReplyDecision::Once => "approved_once".to_string(),
            PermissionReplyDecision::Always => {
                if let (Some(action), Some(raw_pattern)) = (&req.action, &req.pattern) {
                    let pattern = if matches!(
                        action.to_ascii_lowercase().as_str(),
                        "webfetch" | "web_fetch" | "browser_navigate" | "browser_open"
                    ) && (raw_pattern.starts_with("http://") || raw_pattern.starts_with("https://")) {
                        site_scoped_url_pattern(raw_pattern).unwrap_or_else(|_| raw_pattern.clone())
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
                if let Some(guidance) = req.guidance.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
            decided_at_ms: Utc::now().timestamp_millis(),
        };
        self.reply_history.push(outcome.clone());
        outcome
    }

    pub fn record_tool_call(&mut self, session_id: &str, tool_name: &str, input: &Value) -> DoomLoopStatus {
        self.doom_loops.entry(session_id.to_string()).or_default().record_call(tool_name, input)
    }

    pub fn reset_doom_loop(&mut self, session_id: &str) {
        if let Some(det) = self.doom_loops.get_mut(session_id) { det.reset(); }
    }
}
