//! First-class OpenCode agent modes (`Build`, `Plan`, `Explore`), subagents
//! (`General`, `Explore`), hidden system prompts (`Title`, `Summary`, `Compaction`),
//! dynamic `.opencode/{agents,commands}/*.md` + `.fabushi/{agents,commands}/*.md`
//! discovery, live `AGENTS.md`/`CLAUDE.md` `NoticeKind::Instructions` tracking,
//! `SkillLoadError`, and layered `opencode.json(c)` parsing/merging (`OC-F22`).

use crate::opencode_ops::permissions::{
    evaluate_permission_policy, EvaluateOptions, PermissionEffect, PermissionEvaluation,
    PermissionRule,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Hidden system prompt for concise 3-5 word sentence-case session titles.
pub const PROMPT_TITLE: &str = "Generate a concise 3 to 5 word sentence-case title summarizing the user's primary task. Output only the title without quotes or trailing punctuation.";

/// Hidden system prompt for structured turn and session summaries.
pub const PROMPT_SUMMARY: &str = "Summarize the completed work concisely: list modified files, verified behaviors, key design decisions, and any remaining follow-up tasks.";

/// Hidden system prompt for context window compaction.
pub const PROMPT_COMPACTION: &str = "Compact prior conversation history into a dense, lossless engineering handoff preserving exact file paths, symbol names, user constraints, architectural decisions, test status, and pending next steps.";

/// Default relative directory inside `$HOME` or a workspace where `Plan` mode may write plan files.
pub const DEFAULT_PLAN_REL_DIR: &str = ".opencode/plan";

/// Hidden system prompt category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenPromptKind {
    Title,
    Summary,
    Compaction,
}

impl HiddenPromptKind {
    pub const fn prompt_text(&self) -> &'static str {
        match self {
            Self::Title => PROMPT_TITLE,
            Self::Summary => PROMPT_SUMMARY,
            Self::Compaction => PROMPT_COMPACTION,
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Summary => "summary",
            Self::Compaction => "compaction",
        }
    }
}

/// Classification of an agent definition in the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Primary,
    Subagent,
    Hidden,
}

/// Built-in primary agent operating modes (`Build`, `Plan`, `Explore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    #[default]
    Build,
    Plan,
    Explore,
}

impl AgentMode {
    /// Parses a mode string (`build`, `plan`, `explore`), returning a structured validation
    /// error for unknown modes.
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "build" => Ok(Self::Build),
            "plan" => Ok(Self::Plan),
            "explore" => Ok(Self::Explore),
            other => Err(ConfigError::UnknownAgentMode {
                mode: other.to_string(),
                supported: vec!["build".into(), "plan".into(), "explore".into()],
            }),
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
            Self::Explore => "explore",
        }
    }

    /// Cycles primary modes forward (`Build -> Plan -> Explore -> Build`).
    pub const fn cycle_next(&self) -> Self {
        match self {
            Self::Build => Self::Plan,
            Self::Plan => Self::Explore,
            Self::Explore => Self::Build,
        }
    }

    /// Cycles primary modes backward (`Build -> Explore -> Plan -> Build`).
    pub const fn cycle_prev(&self) -> Self {
        match self {
            Self::Build => Self::Explore,
            Self::Plan => Self::Build,
            Self::Explore => Self::Plan,
        }
    }
}

/// Delivery mode for prompt queueing and agent switching so queued prompts
/// (`Delivery::Queue`) never mutate an active running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Immediate,
    Queue,
    Steer,
}

/// Actionable error returned when `Plan` mode blocks a file mutation outside `.opencode/plan/*`.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("Plan mode blocked '{action}' on '{resource}': {hint}")]
pub struct BlockedError {
    pub agent: String,
    pub action: String,
    pub resource: String,
    pub plan_dir: String,
    pub hint: String,
}

impl BlockedError {
    pub fn plan_mode_write_blocked(
        action: impl Into<String>,
        resource: impl Into<String>,
        plan_dir: &Path,
    ) -> Self {
        let action_s = action.into();
        let resource_s = resource.into();
        let plan_dir_s = plan_dir.to_string_lossy().replace('\\', "/");
        let hint = format!(
            "Plan mode is read-only outside '{plan_dir_s}' (.opencode/plan/*). Write plan documents inside '{plan_dir_s}' or ask the user to switch to the Build agent before modifying repository files."
        );
        Self {
            agent: "plan".to_string(),
            action: action_s,
            resource: resource_s,
            plan_dir: plan_dir_s,
            hint,
        }
    }
}

/// Definitive (non-transient) error emitted when a referenced skill fails to load.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("SkillLoadError({skill}): {message}")]
pub struct SkillLoadError {
    pub skill: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub message: String,
}

impl SkillLoadError {
    pub fn new(skill: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            skill: skill.into(),
            path: None,
            message: message.into(),
        }
    }

    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Skill load errors are always definitive failures (`failed_for_sure() == true`).
    pub const fn failed_for_sure(&self) -> bool {
        true
    }

    /// Skill load errors are never transient retries (`transient() == false`).
    pub const fn transient(&self) -> bool {
        false
    }

    /// Extracts a failing skill name from a JSON or plaintext `SkillLoadError` payload.
    pub fn extract_skill_name(raw: &str) -> Option<String> {
        if let Ok(val) = serde_json::from_str::<Value>(raw) {
            let is_skill_err = val
                .get("error")
                .or_else(|| val.get("type"))
                .or_else(|| val.get("code"))
                .and_then(Value::as_str)
                .is_some_and(|s| {
                    s.eq_ignore_ascii_case("SkillLoadError")
                        || s.eq_ignore_ascii_case("skill_load_error")
                });
            if is_skill_err {
                let name = val
                    .get("skill")
                    .or_else(|| val.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown");
                return Some(name.to_string());
            }
        }
        if let Some(idx) = raw.find("SkillLoadError") {
            let tail = raw[idx + "SkillLoadError".len()..]
                .trim_start_matches([':', ' ', '-', '\t', '(']);
            let name: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
                .collect();
            return Some(if name.is_empty() {
                "unknown".to_string()
            } else {
                name
            });
        }
        None
    }
}

/// Structured configuration, agent validation, and JSONC parsing errors.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ConfigError {
    #[error("Unknown agent mode '{mode}'; supported modes: {supported:?}")]
    UnknownAgentMode {
        mode: String,
        supported: Vec<String>,
    },

    #[error("Malformed opencode.json(c) at '{path}' (line {line}): {message}")]
    ParseError {
        path: String,
        line: usize,
        message: String,
    },

    #[error("Validation error in config '{path}': {message}")]
    ValidationError { path: String, message: String },

    #[error("I/O error reading '{path}': {message}")]
    IoError { path: String, message: String },
}

/// Full specification of a built-in or markdown-discovered agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentDefinition {
    pub id: String,
    pub name: String,
    pub kind: AgentKind,
    pub mode: AgentMode,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub hidden: bool,
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unselected_prompt: Option<String>,
    #[serde(default)]
    pub permissions: Vec<PermissionRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
}

/// Builds the permission ruleset for `Plan` mode: read-only everywhere EXCEPT `plan_dir` / `*/.opencode/plan/*`.
pub fn plan_mode_rules(plan_dir: &Path) -> Vec<PermissionRule> {
    let plan_glob = format!(
        "{}/*",
        plan_dir.to_string_lossy().replace('\\', "/").trim_end_matches('/')
    );
    vec![
        PermissionRule::deny("edit", "*")
            .with_reason("Plan mode forbids editing repository files; switch to Build agent"),
        PermissionRule::deny("write", "*")
            .with_reason("Plan mode forbids writing repository files; switch to Build agent"),
        PermissionRule::deny("patch", "*")
            .with_reason("Plan mode forbids patching repository files; switch to Build agent"),
        PermissionRule::allow("edit", "*/.opencode/plan/*")
            .with_reason("Plan mode permits editing plan documents in .opencode/plan"),
        PermissionRule::allow("write", "*/.opencode/plan/*")
            .with_reason("Plan mode permits writing plan documents in .opencode/plan"),
        PermissionRule::allow("patch", "*/.opencode/plan/*")
            .with_reason("Plan mode permits patching plan documents in .opencode/plan"),
        PermissionRule::allow("edit", ".opencode/plan/*")
            .with_reason("Plan mode permits editing workspace .opencode/plan documents"),
        PermissionRule::allow("write", ".opencode/plan/*")
            .with_reason("Plan mode permits writing workspace .opencode/plan documents"),
        PermissionRule::allow("patch", ".opencode/plan/*")
            .with_reason("Plan mode permits patching workspace .opencode/plan documents"),
        PermissionRule::allow("edit", plan_glob.clone())
            .with_reason("Plan mode permits editing configured plan_dir documents"),
        PermissionRule::allow("write", plan_glob.clone())
            .with_reason("Plan mode permits writing configured plan_dir documents"),
        PermissionRule::allow("patch", plan_glob)
            .with_reason("Plan mode permits patching configured plan_dir documents"),
        PermissionRule::ask("read", "*.env*")
            .with_reason("Reading .env files requires explicit approval"),
    ]
}

/// Builds the read-only permission ruleset for `Explore` agent / subagent with `.env` ask guards.
pub fn explore_mode_rules() -> Vec<PermissionRule> {
    vec![
        PermissionRule::deny("*", "*")
            .with_reason("Explore agent is strictly read-only"),
        PermissionRule::allow("read", "*")
            .with_reason("Explore agent may read source files"),
        PermissionRule::allow("glob", "*")
            .with_reason("Explore agent may search file names with glob"),
        PermissionRule::allow("grep", "*")
            .with_reason("Explore agent may search code with grep"),
        PermissionRule::allow("list", "*")
            .with_reason("Explore agent may list directories"),
        PermissionRule::ask("read", "*.env*")
            .with_reason("Explore agent must prompt before reading .env secret files"),
    ]
}

/// Builds the permission ruleset for the `General` subagent (denies recursive `subagent` & `question`).
pub fn general_subagent_rules() -> Vec<PermissionRule> {
    vec![
        PermissionRule::deny("subagent", "*")
            .with_reason("General subagent cannot spawn nested subagents"),
        PermissionRule::deny("task", "*")
            .with_reason("General subagent cannot spawn nested task subagents"),
        PermissionRule::deny("question", "*")
            .with_reason("General subagent cannot prompt user interactively"),
        PermissionRule::ask("read", "*.env*")
            .with_reason("Reading .env files requires explicit approval"),
    ]
}

/// Checks whether a tool action on `resource` is permitted under `Plan` mode, returning an
/// actionable [`BlockedError`] whenever an `edit`/`write`/`patch` targets a path outside `plan_dir`.
pub fn check_plan_mode_action(
    plan_dir: &Path,
    action: &str,
    resource: &str,
) -> Result<PermissionEvaluation, BlockedError> {
    let rules = plan_mode_rules(plan_dir);
    let eval = evaluate_permission_policy(action, resource, &rules, &[], EvaluateOptions::default());
    if eval.decision == PermissionEffect::Deny {
        return Err(BlockedError::plan_mode_write_blocked(
            action, resource, plan_dir,
        ));
    }
    Ok(eval)
}

/// Returns all built-in OpenCode agents (`Build`, `Plan`, `Explore` primaries; `General` and
/// `Explore` subagents; `Title`, `Summary`, `Compaction` hidden prompts).
pub fn builtin_agents(plan_dir: &Path) -> Vec<AgentDefinition> {
    let plan_dir_display = plan_dir.to_string_lossy().replace('\\', "/");
    vec![
        AgentDefinition {
            id: "build".to_string(),
            name: "Build".to_string(),
            kind: AgentKind::Primary,
            mode: AgentMode::Build,
            description: "Primary engineering agent with full read, edit, shell, and verification tools.".to_string(),
            model: None,
            temperature: None,
            hidden: false,
            system_prompt: "You are the Build primary agent. Implement, edit, verify, and test changes directly in the repository.".to_string(),
            unselected_prompt: None,
            permissions: vec![
                PermissionRule::allow("read", "*"),
                PermissionRule::allow("edit", "*"),
                PermissionRule::allow("write", "*"),
                PermissionRule::allow("patch", "*"),
                PermissionRule::allow("glob", "*"),
                PermissionRule::allow("grep", "*"),
                PermissionRule::ask("read", "*.env*"),
                PermissionRule::ask("external_directory", "*"),
            ],
            source_path: None,
        },
        AgentDefinition {
            id: "plan".to_string(),
            name: "Plan".to_string(),
            kind: AgentKind::Primary,
            mode: AgentMode::Plan,
            description: "Read-only architecture and planning agent; writes strictly confined to .opencode/plan/*.".to_string(),
            model: None,
            temperature: None,
            hidden: false,
            system_prompt: format!(
                "You are the Plan primary agent. Inspect the codebase read-only and draft plans inside '{plan_dir_display}' (.opencode/plan/*). Do not modify source files; ask the user to switch to Build mode when ready to implement."
            ),
            unselected_prompt: Some(
                "Plan mode is no longer active; Build mode edits are now enabled.".to_string(),
            ),
            permissions: plan_mode_rules(plan_dir),
            source_path: None,
        },
        AgentDefinition {
            id: "explore".to_string(),
            name: "Explore".to_string(),
            kind: AgentKind::Primary,
            mode: AgentMode::Explore,
            description: "Fast read-only codebase exploration agent with .env confirmation guard.".to_string(),
            model: None,
            temperature: None,
            hidden: false,
            system_prompt: "You are the Explore agent. Answer questions by searching and reading repository files without modifying disk state.".to_string(),
            unselected_prompt: None,
            permissions: explore_mode_rules(),
            source_path: None,
        },
        AgentDefinition {
            id: "general".to_string(),
            name: "General".to_string(),
            kind: AgentKind::Subagent,
            mode: AgentMode::Build,
            description: "General-purpose delegated subagent (denies nested subagent/question calls).".to_string(),
            model: None,
            temperature: None,
            hidden: false,
            system_prompt: "You are the General subagent. Execute your scoped delegated task autonomously and report concise verified results back to the parent session.".to_string(),
            unselected_prompt: None,
            permissions: general_subagent_rules(),
            source_path: None,
        },
        AgentDefinition {
            id: "explore_subagent".to_string(),
            name: "Explore (Subagent)".to_string(),
            kind: AgentKind::Subagent,
            mode: AgentMode::Explore,
            description: "Read-only delegated codebase search subagent.".to_string(),
            model: None,
            temperature: None,
            hidden: false,
            system_prompt: "You are the Explore subagent. Perform read-only search and analysis; never modify files.".to_string(),
            unselected_prompt: None,
            permissions: explore_mode_rules(),
            source_path: None,
        },
        AgentDefinition {
            id: "title".to_string(),
            name: "Title".to_string(),
            kind: AgentKind::Hidden,
            mode: AgentMode::Explore,
            description: "Hidden prompt agent for session title generation.".to_string(),
            model: None,
            temperature: Some(0.2),
            hidden: true,
            system_prompt: PROMPT_TITLE.to_string(),
            unselected_prompt: None,
            permissions: vec![PermissionRule::deny("*", "*")],
            source_path: None,
        },
        AgentDefinition {
            id: "summary".to_string(),
            name: "Summary".to_string(),
            kind: AgentKind::Hidden,
            mode: AgentMode::Explore,
            description: "Hidden prompt agent for turn/session summaries.".to_string(),
            model: None,
            temperature: Some(0.2),
            hidden: true,
            system_prompt: PROMPT_SUMMARY.to_string(),
            unselected_prompt: None,
            permissions: vec![PermissionRule::deny("*", "*")],
            source_path: None,
        },
        AgentDefinition {
            id: "compaction".to_string(),
            name: "Compaction".to_string(),
            kind: AgentKind::Hidden,
            mode: AgentMode::Explore,
            description: "Hidden prompt agent for context compaction.".to_string(),
            model: None,
            temperature: Some(0.1),
            hidden: true,
            system_prompt: PROMPT_COMPACTION.to_string(),
            unselected_prompt: None,
            permissions: vec![PermissionRule::deny("*", "*")],
            source_path: None,
        },
    ]
}

/// Tracks active vs queued session agent mode so switching agent during `Delivery::Queue`
/// records the queued mode without mutating the currently running turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentModeState {
    pub session_id: String,
    pub active_mode: AgentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_mode: Option<AgentMode>,
    pub turn_running: bool,
}

/// Response DTO returned when switching a session's agent mode (`POST /sessions/{id}/mode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeSwitchResult {
    pub ok: bool,
    pub session_id: String,
    pub mode: String,
    pub agent: String,
    pub active_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_mode: Option<String>,
    pub mutated_running_turn: bool,
}

impl SessionAgentModeState {
    pub fn new(session_id: impl Into<String>, initial: AgentMode) -> Self {
        Self {
            session_id: session_id.into(),
            active_mode: initial,
            queued_mode: None,
            turn_running: false,
        }
    }

    /// Applies an agent mode choice respecting `delivery`:
    /// - When `turn_running && delivery == Delivery::Queue`, stores `queued_mode` without
    ///   mutating `active_mode` of the in-flight turn.
    /// - Otherwise updates `active_mode` immediately and clears any queued override.
    pub fn apply_choice(&mut self, next_mode: AgentMode, delivery: Delivery) -> ModeSwitchResult {
        if self.turn_running && delivery == Delivery::Queue {
            self.queued_mode = Some(next_mode);
            return ModeSwitchResult {
                ok: true,
                session_id: self.session_id.clone(),
                mode: next_mode.as_str().to_string(),
                agent: next_mode.as_str().to_string(),
                active_mode: self.active_mode.as_str().to_string(),
                queued_mode: Some(next_mode.as_str().to_string()),
                mutated_running_turn: false,
            };
        }
        self.active_mode = next_mode;
        self.queued_mode = None;
        ModeSwitchResult {
            ok: true,
            session_id: self.session_id.clone(),
            mode: next_mode.as_str().to_string(),
            agent: next_mode.as_str().to_string(),
            active_mode: self.active_mode.as_str().to_string(),
            queued_mode: None,
            mutated_running_turn: false,
        }
    }

    /// Promotes any `queued_mode` to `active_mode` once the active turn finishes.
    pub fn on_turn_finished(&mut self) {
        self.turn_running = false;
        if let Some(next) = self.queued_mode.take() {
            self.active_mode = next;
        }
    }
}

mod discovery;
pub use discovery::*;
