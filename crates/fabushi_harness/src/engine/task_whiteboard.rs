//! Role-scoped Compact Step Whiteboard Ledger, read-only paginated `step_details`,
//! safe cut-point `ContextCompactor`, archive lineage `recall_context`, and old-image pruning.
//!
//! Architectural invariants:
//! - Steps never leak raw full tool trajectories into sibling executors. Each role sees a
//!   bounded view: Executors see transitive dependency cited evidence (<= 2,000 chars) +
//!   last 3 observations (<= 240 chars) and 240-char summaries for other steps; Planners see
//!   compact 240-char summaries; Assessors see full untruncated observations for active plan
//!   steps and compact summaries for dropped/historical steps.
//! - `step_details`, `load_capability`, `search_tools`, and `recall_context` are strictly
//!   non-evidence tools (`NON_EVIDENCE_TOOLS`) and can never be cited as step/assessment proof.
//! - Context compaction triggers on token budget OR >= 20 MiB cumulative image bytes, cuts
//!   ONLY between complete tool-call/result exchanges, preserves revealed deferred tools,
//!   archives the full trace (`context-<32hex>.json`), validates all 5 summary sections +
//!   strict size reduction, and falls back to old-screenshot pruning after 3 consecutive failures.

use std::collections::{BTreeSet, HashMap, HashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

/// Character budget for brief observation excerpts in Planner & non-dependency views.
pub const WHITEBOARD_BRIEF_CHARS: usize = 240;
/// Character budget for cited evidence observations of transitive dependency steps.
pub const WHITEBOARD_EVIDENCE_CHARS: usize = 2_000;
/// Number of trailing recent observations surfaced for dependency or non-completed steps.
pub const WHITEBOARD_TAIL_OBSERVATIONS: usize = 3;
/// Maximum characters for redacted argument summaries in brief ledger entries.
pub const WHITEBOARD_BRIEF_ARGS_CHARS: usize = 200;
/// Page size for read-only `step_details` and `recall_context` pagination.
pub const WHITEBOARD_PAGE_CHARS: usize = 6_000;
/// Cumulative screenshot byte ceiling triggering compaction even before token threshold (20 MiB).
pub const MAX_COMPACTION_IMAGE_BYTES: usize = 20_000_000;
/// Fixed estimated tokens assigned per media/image attachment during compaction checks.
pub const COMPACTION_TOKENS_PER_MEDIA: usize = 4_096;
/// Default reserved output tokens subtracted from `context_window` when computing threshold.
pub const DEFAULT_COMPACTION_OUTPUT_RESERVE: usize = 4_096;
/// Consecutive summary failures before falling back strictly to old-image pruning for the step.
pub const MAX_COMPACTION_SUMMARY_FAILURES: u32 = 3;
/// Replacement marker inserted when pruning historical screenshots.
pub const COMPACTION_IMAGE_PLACEHOLDER: &str =
    "[Historical screenshot pruned to fit context budget; inspect saved observation artifact if needed]";

/// Tools whose observations are history/discovery metadata and MUST NEVER be cited as evidence.
pub const NON_EVIDENCE_TOOLS: &[&str] = &[
    "step_details",
    "load_capability",
    "search_tools",
    "tool_search",
    "recall_context",
];

/// Required headings that every compacted handoff summary MUST contain.
pub const COMPACTION_REQUIRED_SECTIONS: &[&str] = &[
    "OBJECTIVE AND CONSTRAINTS",
    "VERIFIED PROGRESS",
    "WORKING STATE",
    "UNRESOLVED DETAILS",
    "REMAINING WORK",
];

/// Returns `true` when `tool_name` is a history/discovery meta-tool ineligible as evidence.
pub fn is_non_evidence_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    NON_EVIDENCE_TOOLS.contains(&lower.as_str())
}

/// Errors produced by whiteboard paging, archive lineage, and context compaction.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WhiteboardError {
    #[error("step `{step_id}` not found in task whiteboard")]
    StepNotFound { step_id: String },
    #[error("invalid archive identifier `{archive_id}` (expected `context-<32hex>.json`)")]
    InvalidArchiveId { archive_id: String },
    #[error("archive `{archive_id}` escapes artifacts directory or is a symlink")]
    UnsafeArchivePath { archive_id: String },
    #[error("archive `{archive_id}` not found or unreadable: {reason}")]
    ArchiveUnavailable { archive_id: String, reason: String },
    #[error("invalid pagination offset {offset}")]
    InvalidOffset { offset: usize },
    #[error("archive persistence failed: {reason}")]
    Io { reason: String },
}

/// Role determining how much observation detail is exposed in the rendered whiteboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteboardRole {
    Executor,
    Planner,
    Assessor,
}

/// Recorded tool observation belonging to a single plan step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepObservation {
    pub observation_id: String,
    pub tool: String,
    /// Redacted selector-only arguments (non-selector values replaced with `"[redacted]"`).
    #[serde(default)]
    pub arguments: Value,
    pub output: String,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub recorded_at_ms: i64,
}

impl StepObservation {
    /// Builds an observation while sanitizing raw arguments down to safe enum selectors only.
    pub fn from_raw(
        observation_id: impl Into<String>,
        tool: impl Into<String>,
        raw_args: &Value,
        output: impl Into<String>,
        artifacts: Vec<String>,
        is_error: bool,
        recorded_at_ms: i64,
    ) -> Self {
        let tool_name = tool.into();
        Self {
            observation_id: observation_id.into(),
            arguments: redact_observation_arguments(&tool_name, raw_args),
            tool: tool_name,
            output: output.into(),
            artifacts,
            is_error,
            recorded_at_ms,
        }
    }
}

/// Retains only safe high-level enum selector fields from raw tool arguments and replaces
/// every other value with `"[redacted]"` so sensitive payloads never bleed into cross-step logs.
pub fn redact_observation_arguments(tool_name: &str, raw_args: &Value) -> Value {
    let lower = tool_name.trim().to_ascii_lowercase();
    let Some(obj) = raw_args.as_object() else {
        return Value::String("[redacted]".to_string());
    };
    let allowed_key: Option<&str> = match lower.as_str() {
        "computer" | "computer_use" => Some("action"),
        "accessibility" | "browser" | "terminal" | "local_file" => Some("command"),
        "load_capability" => Some("id"),
        _ => None,
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if lower == "computer_action" && k == "actions" {
            if let Some(arr) = v.as_array() {
                let actions: Vec<Value> = arr
                    .iter()
                    .map(|item| {
                        item.get("action")
                            .and_then(Value::as_str)
                            .map(|a| json!({ "action": a }))
                            .unwrap_or_else(|| Value::String("[redacted]".to_string()))
                    })
                    .collect();
                out.insert(k.clone(), Value::Array(actions));
                continue;
            }
        }
        if allowed_key == Some(k.as_str()) {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), Value::String(s.to_string()));
                continue;
            }
        }
        out.insert(k.clone(), Value::String("[redacted]".to_string()));
    }
    Value::Object(out)
}

/// Structured completion output produced by an executor finishing a plan step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepCompletionOutput {
    pub status: String,
    pub conclusion: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub facts: Vec<String>,
}

/// Lightweight step summary input consumed by the whiteboard renderer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WhiteboardStepRecord {
    pub step_id: String,
    pub profile: String,
    pub description: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub skills_assigned: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<StepCompletionOutput>,
    #[serde(default)]
    pub observations: Vec<StepObservation>,
}

/// Rendered observation entry inside a role-scoped whiteboard view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedObservation {
    pub observation_id: String,
    pub tool: String,
    pub arguments: Value,
    pub output: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    pub is_error: bool,
}

/// Rendered per-step ledger entry tailored to `WhiteboardRole`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedWhiteboardEntry {
    pub step_id: String,
    pub profile: String,
    pub description: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills_assigned: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills_loaded: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<StepCompletionOutput>,
    pub observations: Vec<RenderedObservation>,
    pub omitted_observations: usize,
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `... [<N> more characters]`.
pub fn truncate_with_omission_note(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars).collect();
    let remaining = total.saturating_sub(max_chars);
    format!("{kept}... [{remaining} more characters]")
}

/// Computes the transitive set of ancestor dependency IDs for `target_step_id` via DFS.
pub fn compute_transitive_dependencies(
    steps: &[WhiteboardStepRecord],
    target_step_id: &str,
) -> HashSet<String> {
    let dep_map: HashMap<&str, &[String]> = steps
        .iter()
        .map(|s| (s.step_id.as_str(), s.dependencies.as_slice()))
        .collect();
    let mut visited = HashSet::new();
    let mut stack: Vec<&str> = dep_map
        .get(target_step_id)
        .map(|deps| deps.iter().map(String::as_str).collect())
        .unwrap_or_default();
    while let Some(cur) = stack.pop() {
        if visited.insert(cur.to_string()) {
            if let Some(next_deps) = dep_map.get(cur) {
                for dep in *next_deps {
                    if !visited.contains(dep.as_str()) {
                        stack.push(dep.as_str());
                    }
                }
            }
        }
    }
    visited
}

fn render_obs_truncated(obs: &StepObservation, output_cap: usize, brief_args: bool) -> RenderedObservation {
    let args = if brief_args {
        let serialized = serde_json::to_string(&obs.arguments).unwrap_or_default();
        if serialized.chars().count() > WHITEBOARD_BRIEF_ARGS_CHARS {
            Value::String(truncate_with_omission_note(
                &serialized,
                WHITEBOARD_BRIEF_ARGS_CHARS,
            ))
        } else {
            obs.arguments.clone()
        }
    } else {
        obs.arguments.clone()
    };
    RenderedObservation {
        observation_id: obs.observation_id.clone(),
        tool: obs.tool.clone(),
        arguments: args,
        output: truncate_with_omission_note(&obs.output, output_cap),
        artifacts: obs.artifacts.clone(),
        is_error: obs.is_error,
    }
}

/// Renders the compact role-scoped whiteboard ledger for `role`.
///
/// - `Executor`: requires `focus_step_id` to resolve transitive dependencies (`2,000`-char cited
///   evidence + last 3 observations at `240` chars); non-dependency steps get `240`-char cited
///   evidence (+ last 3 at `240` chars if not completed).
/// - `Planner`: all steps receive `240`-char cited evidence (+ last 3 for non-completed).
/// - `Assessor`: steps in `active_plan_ids` receive full untruncated observations; dropped/other
///   steps receive `240`-char summary entries.
pub fn render_whiteboard_for_role(
    role: WhiteboardRole,
    steps: &[WhiteboardStepRecord],
    active_plan_ids: &HashSet<String>,
    focus_step_id: Option<&str>,
) -> Vec<RenderedWhiteboardEntry> {
    render_whiteboard_for_role_with_deps(role, steps, active_plan_ids, focus_step_id, None)
}

/// Renders the compact role-scoped whiteboard ledger for `role`, optionally merging planned
/// step dependency edges from `extra_dep_graph` so an in-progress `focus_step_id` resolves its
/// transitive completed ancestors even before its own `StepResultRecord` exists.
pub fn render_whiteboard_for_role_with_deps(
    role: WhiteboardRole,
    steps: &[WhiteboardStepRecord],
    active_plan_ids: &HashSet<String>,
    focus_step_id: Option<&str>,
    extra_dep_graph: Option<&HashMap<String, Vec<String>>>,
) -> Vec<RenderedWhiteboardEntry> {
    let transitive_deps = match (role, focus_step_id) {
        (WhiteboardRole::Executor, Some(sid)) => {
            if let Some(extra) = extra_dep_graph {
                let mut combined: HashMap<&str, &[String]> = extra
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_slice()))
                    .collect();
                for s in steps {
                    combined.entry(s.step_id.as_str()).or_insert(s.dependencies.as_slice());
                }
                let mut visited = HashSet::new();
                let mut stack: Vec<&str> = combined
                    .get(sid)
                    .map(|deps| deps.iter().map(String::as_str).collect())
                    .unwrap_or_default();
                while let Some(cur) = stack.pop() {
                    if visited.insert(cur.to_string()) {
                        if let Some(next_deps) = combined.get(cur) {
                            for dep in *next_deps {
                                if !visited.contains(dep.as_str()) {
                                    stack.push(dep.as_str());
                                }
                            }
                        }
                    }
                }
                visited
            } else {
                compute_transitive_dependencies(steps, sid)
            }
        }
        _ => HashSet::new(),
    };
    let mut rendered = Vec::with_capacity(steps.len());

    for step in steps {
        let mut skills_loaded = Vec::new();
        let mut loaded_seen = HashSet::new();
        let mut non_skill_obs: Vec<&StepObservation> = Vec::new();
        for obs in &step.observations {
            if obs.tool.eq_ignore_ascii_case("load_capability") {
                if let Some(id) = obs.arguments.get("id").and_then(Value::as_str) {
                    if loaded_seen.insert(id.to_string()) {
                        skills_loaded.push(id.to_string());
                    }
                }
            } else {
                non_skill_obs.push(obs);
            }
        }

        let cited_ids: HashSet<&str> = step
            .output
            .as_ref()
            .map(|o| o.evidence.iter().map(String::as_str).collect())
            .unwrap_or_default();

        let is_full = role == WhiteboardRole::Assessor && active_plan_ids.contains(&step.step_id);
        let is_dep = role == WhiteboardRole::Executor && transitive_deps.contains(&step.step_id);
        let include_tail = is_dep || step.status != "completed";

        let mut chosen: Vec<RenderedObservation> = Vec::new();
        if is_full {
            for obs in &non_skill_obs {
                chosen.push(RenderedObservation {
                    observation_id: obs.observation_id.clone(),
                    tool: obs.tool.clone(),
                    arguments: obs.arguments.clone(),
                    output: obs.output.clone(),
                    artifacts: obs.artifacts.clone(),
                    is_error: obs.is_error,
                });
            }
        } else {
            let tail_start = non_skill_obs.len().saturating_sub(WHITEBOARD_TAIL_OBSERVATIONS);
            let mut included_indices = BTreeSet::new();
            for (idx, obs) in non_skill_obs.iter().enumerate() {
                if cited_ids.contains(obs.observation_id.as_str()) {
                    included_indices.insert(idx);
                }
            }
            if include_tail {
                for idx in tail_start..non_skill_obs.len() {
                    included_indices.insert(idx);
                }
            }
            for idx in included_indices {
                let obs = non_skill_obs[idx];
                let is_cited = cited_ids.contains(obs.observation_id.as_str());
                let cap = if is_dep && is_cited {
                    WHITEBOARD_EVIDENCE_CHARS
                } else {
                    WHITEBOARD_BRIEF_CHARS
                };
                let brief_args = !(is_dep && is_cited);
                chosen.push(render_obs_truncated(obs, cap, brief_args));
            }
        }

        let omitted = non_skill_obs.len().saturating_sub(chosen.len());
        rendered.push(RenderedWhiteboardEntry {
            step_id: step.step_id.clone(),
            profile: step.profile.clone(),
            description: step.description.clone(),
            status: step.status.clone(),
            error: step.error.clone(),
            skills_assigned: step.skills_assigned.clone(),
            skills_loaded,
            uncertain_call_id: step.uncertain_call_id.clone(),
            output: step.output.clone(),
            observations: chosen,
            omitted_observations: omitted,
        });
    }
    rendered
}

/// Paginated response returned by read-only `step_details` (strictly non-citable as evidence).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDetailsPage {
    pub step_id: String,
    pub content: String,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub total_chars: usize,
    pub historical: bool,
}

/// Reads full historical observations of a prior step in 6,000-character pages.
pub fn read_step_details(
    steps: &[WhiteboardStepRecord],
    step_id: &str,
    observation_id: Option<&str>,
    offset: usize,
) -> Result<StepDetailsPage, WhiteboardError> {
    let step = steps
        .iter()
        .find(|s| s.step_id == step_id)
        .ok_or_else(|| WhiteboardError::StepNotFound {
            step_id: step_id.to_string(),
        })?;
    let filtered: Vec<&StepObservation> = step
        .observations
        .iter()
        .filter(|o| match observation_id {
            Some(oid) => o.observation_id == oid,
            None => true,
        })
        .collect();
    let payload = serde_json::to_string_pretty(&filtered).unwrap_or_else(|_| "[]".to_string());
    let chars: Vec<char> = payload.chars().collect();
    let total_chars = chars.len();
    if offset > total_chars {
        return Err(WhiteboardError::InvalidOffset { offset });
    }
    let end = (offset + WHITEBOARD_PAGE_CHARS).min(total_chars);
    let content: String = chars[offset..end].iter().collect();
    let next_offset = if end < total_chars { Some(end) } else { None };
    Ok(StepDetailsPage {
        step_id: step.step_id.clone(),
        content,
        offset,
        next_offset,
        total_chars,
        historical: true,
    })
}

