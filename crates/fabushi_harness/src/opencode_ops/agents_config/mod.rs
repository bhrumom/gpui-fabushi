//! First-class OpenCode agent modes (`Build`, `Plan`, `Explore`), subagents,
//! hidden system prompts, and session agent mode state (`OC-F22`).

use super::permissions::{
    EvaluateOptions, PermissionEffect, PermissionEvaluation, PermissionRule,
    evaluate_permission_policy,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const PROMPT_TITLE: &str = "Generate a concise 3 to 5 word sentence-case title summarizing the user's primary task. Output only the title without quotes or trailing punctuation.";
pub const PROMPT_SUMMARY: &str = "Summarize the completed work concisely: list modified files, verified behaviors, key design decisions, and any remaining follow-up tasks.";
pub const PROMPT_COMPACTION: &str = "Compact prior conversation history into a dense, lossless engineering handoff preserving exact file paths, symbol names, user constraints, architectural decisions, test status, and pending next steps.";
pub const DEFAULT_PLAN_REL_DIR: &str = ".opencode/plan";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Primary,
    Subagent,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    #[default]
    Build,
    Plan,
    Explore,
}

impl AgentMode {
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

    pub const fn cycle_next(&self) -> Self {
        match self {
            Self::Build => Self::Plan,
            Self::Plan => Self::Explore,
            Self::Explore => Self::Build,
        }
    }

    pub const fn cycle_prev(&self) -> Self {
        match self {
            Self::Build => Self::Explore,
            Self::Plan => Self::Build,
            Self::Explore => Self::Plan,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Immediate,
    Queue,
    Steer,
}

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
        let plan_dir_s = plan_dir.to_string_lossy().replace('\\', "/");
        Self {
            agent: "plan".to_string(),
            action: action.into(),
            resource: resource.into(),
            hint: format!(
                "Plan mode is read-only outside '{plan_dir_s}' (.opencode/plan/*). Write plan documents inside '{plan_dir_s}' or ask the user to switch to the Build agent before modifying repository files."
            ),
            plan_dir: plan_dir_s,
        }
    }
}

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

    pub const fn failed_for_sure(&self) -> bool {
        true
    }

    pub const fn transient(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ConfigError {
    #[error("Unknown agent mode '{mode}'; supported modes: {supported:?}")]
    UnknownAgentMode { mode: String, supported: Vec<String> },
    #[error("Malformed opencode.json(c) at '{path}' (line {line}): {message}")]
    ParseError { path: String, line: usize, message: String },
    #[error("Validation error in config '{path}': {message}")]
    ValidationError { path: String, message: String },
    #[error("I/O error reading '{path}': {message}")]
    IoError { path: String, message: String },
}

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

pub fn plan_mode_rules(plan_dir: &Path) -> Vec<PermissionRule> {
    let plan_glob = format!(
        "{}/*",
        plan_dir
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
    );
    let mut rules = Vec::with_capacity(13);
    for (act, verb) in [("edit", "editing"), ("write", "writing"), ("patch", "patching")] {
        rules.push(PermissionRule::deny(act, "*").with_reason(format!(
            "Plan mode forbids {verb} repository files; switch to Build agent"
        )));
    }
    for (pat, scope) in [
        ("*/.opencode/plan/*", "plan documents in .opencode/plan"),
        (".opencode/plan/*", "workspace .opencode/plan documents"),
        (plan_glob.as_str(), "configured plan_dir documents"),
    ] {
        for (act, verb) in [("edit", "editing"), ("write", "writing"), ("patch", "patching")] {
            rules.push(
                PermissionRule::allow(act, pat)
                    .with_reason(format!("Plan mode permits {verb} {scope}")),
            );
        }
    }
    rules.push(
        PermissionRule::ask("read", "*.env*")
            .with_reason("Reading .env files requires explicit approval"),
    );
    rules
}

pub fn explore_mode_rules() -> Vec<PermissionRule> {
    vec![
        PermissionRule::deny("*", "*").with_reason("Explore agent is strictly read-only"),
        PermissionRule::allow("read", "*").with_reason("Explore agent may read source files"),
        PermissionRule::allow("glob", "*")
            .with_reason("Explore agent may search file names with glob"),
        PermissionRule::allow("grep", "*").with_reason("Explore agent may search code with grep"),
        PermissionRule::allow("list", "*").with_reason("Explore agent may list directories"),
        PermissionRule::ask("read", "*.env*")
            .with_reason("Explore agent must prompt before reading .env secret files"),
    ]
}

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

pub fn check_plan_mode_action(
    plan_dir: &Path,
    action: &str,
    resource: &str,
) -> Result<PermissionEvaluation, BlockedError> {
    let rules = plan_mode_rules(plan_dir);
    let eval =
        evaluate_permission_policy(action, resource, &rules, &[], EvaluateOptions::default());
    if eval.decision == PermissionEffect::Deny {
        return Err(BlockedError::plan_mode_write_blocked(
            action, resource, plan_dir,
        ));
    }
    Ok(eval)
}

#[allow(clippy::too_many_arguments)]
fn builtin_agent(
    id: &str,
    name: &str,
    kind: AgentKind,
    mode: AgentMode,
    description: &str,
    temperature: Option<f32>,
    system_prompt: impl Into<String>,
    unselected_prompt: Option<&str>,
    permissions: Vec<PermissionRule>,
) -> AgentDefinition {
    AgentDefinition {
        id: id.to_string(),
        name: name.to_string(),
        kind,
        mode,
        description: description.to_string(),
        model: None,
        temperature,
        hidden: kind == AgentKind::Hidden,
        system_prompt: system_prompt.into(),
        unselected_prompt: unselected_prompt.map(ToString::to_string),
        permissions,
        source_path: None,
    }
}

pub fn builtin_agents(plan_dir: &Path) -> Vec<AgentDefinition> {
    let plan_dir_display = plan_dir.to_string_lossy().replace('\\', "/");
    let build_perms: Vec<PermissionRule> = ["read", "edit", "write", "patch", "glob", "grep"]
        .into_iter()
        .map(|a| PermissionRule::allow(a, "*"))
        .chain([
            PermissionRule::ask("read", "*.env*"),
            PermissionRule::ask("external_directory", "*"),
        ])
        .collect();
    vec![
        builtin_agent(
            "build", "Build", AgentKind::Primary, AgentMode::Build,
            "Primary engineering agent with full read, edit, shell, and verification tools.",
            None,
            "You are the Build primary agent. Implement, edit, verify, and test changes directly in the repository.",
            None, build_perms,
        ),
        builtin_agent(
            "plan", "Plan", AgentKind::Primary, AgentMode::Plan,
            "Read-only architecture and planning agent; writes strictly confined to .opencode/plan/*.",
            None,
            format!("You are the Plan primary agent. Inspect the codebase read-only and draft plans inside '{plan_dir_display}' (.opencode/plan/*). Do not modify source files; ask the user to switch to Build mode when ready to implement."),
            Some("Plan mode is no longer active; Build mode edits are now enabled."),
            plan_mode_rules(plan_dir),
        ),
        builtin_agent(
            "explore", "Explore", AgentKind::Primary, AgentMode::Explore,
            "Fast read-only codebase exploration agent with .env confirmation guard.",
            None,
            "You are the Explore agent. Answer questions by searching and reading repository files without modifying disk state.",
            None, explore_mode_rules(),
        ),
        builtin_agent(
            "general", "General", AgentKind::Subagent, AgentMode::Build,
            "General-purpose delegated subagent (denies nested subagent/question calls).",
            None,
            "You are the General subagent. Execute your scoped delegated task autonomously and report concise verified results back to the parent session.",
            None, general_subagent_rules(),
        ),
        builtin_agent(
            "explore_subagent", "Explore (Subagent)", AgentKind::Subagent, AgentMode::Explore,
            "Read-only delegated codebase search subagent.",
            None,
            "You are the Explore subagent. Perform read-only search and analysis; never modify files.",
            None, explore_mode_rules(),
        ),
        builtin_agent(
            "title", "Title", AgentKind::Hidden, AgentMode::Explore,
            "Hidden prompt agent for session title generation.",
            Some(0.2), PROMPT_TITLE, None, vec![PermissionRule::deny("*", "*")],
        ),
        builtin_agent(
            "summary", "Summary", AgentKind::Hidden, AgentMode::Explore,
            "Hidden prompt agent for turn/session summaries.",
            Some(0.2), PROMPT_SUMMARY, None, vec![PermissionRule::deny("*", "*")],
        ),
        builtin_agent(
            "compaction", "Compaction", AgentKind::Hidden, AgentMode::Explore,
            "Hidden prompt agent for context compaction.",
            Some(0.1), PROMPT_COMPACTION, None, vec![PermissionRule::deny("*", "*")],
        ),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentModeState {
    pub session_id: String,
    pub active_mode: AgentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_mode: Option<AgentMode>,
    pub turn_running: bool,
}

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

    pub fn apply_choice(&mut self, next_mode: AgentMode, delivery: Delivery) -> ModeSwitchResult {
        let queued = if self.turn_running && delivery == Delivery::Queue {
            self.queued_mode = Some(next_mode);
            Some(next_mode.as_str().to_string())
        } else {
            self.active_mode = next_mode;
            self.queued_mode = None;
            None
        };
        ModeSwitchResult {
            ok: true,
            session_id: self.session_id.clone(),
            mode: next_mode.as_str().to_string(),
            agent: next_mode.as_str().to_string(),
            active_mode: self.active_mode.as_str().to_string(),
            queued_mode: queued,
            mutated_running_turn: false,
        }
    }
}

mod discovery;
pub use discovery::*;
