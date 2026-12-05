use super::*;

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
