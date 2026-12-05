//! First-class OpenCode agent modes (`Build`, `Plan`, `Explore`), subagents
//! (`General`, `Explore`), hidden system prompts (`Title`, `Summary`, `Compaction`),
//! dynamic `.opencode/{agents,commands}/*.md` + `.fabushi/{agents,commands}/*.md`
//! discovery, live `AGENTS.md`/`CLAUDE.md` `NoticeKind::Instructions` tracking,
//! `SkillLoadError`, and layered `opencode.json(c)` parsing/merging (`OC-F22`).

use crate::opencode::permissions::{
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

/// Custom slash command discovered from `.opencode/commands/*.md` or `.fabushi/commands/*.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredCommand {
    pub name: String,
    pub description: String,
    pub template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub source_namespace: String,
    pub source_path: PathBuf,
}

/// Bundle of discovered custom agents and custom commands under `.opencode/` and `.fabushi/`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredExtensions {
    pub agents: Vec<AgentDefinition>,
    pub commands: Vec<DiscoveredCommand>,
}

/// Discovers custom agents (`{agents}/*.md`) and commands (`{commands}/*.md`) from both
/// `.opencode` and `.fabushi` across `search_roots` (ordered lowest -> highest precedence;
/// later roots override earlier roots on matching name).
pub fn discover_custom_agents_and_commands(
    search_roots: &[&Path],
    plan_dir: &Path,
) -> Result<DiscoveredExtensions, ConfigError> {
    let mut agents_by_id: BTreeMap<String, AgentDefinition> = BTreeMap::new();
    let mut cmds_by_name: BTreeMap<String, DiscoveredCommand> = BTreeMap::new();

    for root in search_roots {
        for namespace in [".opencode", ".fabushi"] {
            let ns_dir = root.join(namespace);
            let agents_dir = ns_dir.join("agents");
            if agents_dir.is_dir() {
                for md_path in sorted_markdown_files(&agents_dir)? {
                    let raw = read_utf8_file(&md_path)?;
                    let agent = parse_agent_markdown(&md_path, &raw, plan_dir)?;
                    agents_by_id.insert(agent.id.clone(), agent);
                }
            }
            let commands_dir = ns_dir.join("commands");
            if commands_dir.is_dir() {
                for md_path in sorted_markdown_files(&commands_dir)? {
                    let raw = read_utf8_file(&md_path)?;
                    let cmd = parse_command_markdown(&md_path, namespace, &raw)?;
                    cmds_by_name.insert(cmd.name.clone(), cmd);
                }
            }
        }
    }

    Ok(DiscoveredExtensions {
        agents: agents_by_id.into_values().collect(),
        commands: cmds_by_name.into_values().collect(),
    })
}

fn sorted_markdown_files(dir: &Path) -> Result<Vec<PathBuf>, ConfigError> {
    let entries = std::fs::read_dir(dir).map_err(|e| ConfigError::IoError {
        path: dir.display().to_string(),
        message: e.to_string(),
    })?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| ConfigError::IoError {
            path: dir.display().to_string(),
            message: e.to_string(),
        })?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn read_utf8_file(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|e| ConfigError::IoError {
        path: path.display().to_string(),
        message: e.to_string(),
    })
}

fn split_frontmatter(raw: &str) -> (BTreeMap<String, String>, String) {
    let trimmed_bom = raw.trim_start_matches('\u{feff}');
    let mut lines = trimmed_bom.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (BTreeMap::new(), trimmed_bom.trim().to_string());
    }
    let mut meta = BTreeMap::new();
    let mut body_lines = Vec::new();
    let mut in_frontmatter = true;

    for line in lines {
        if in_frontmatter {
            if line.trim() == "---" {
                in_frontmatter = false;
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
                if !key.is_empty() {
                    meta.insert(key, val);
                }
            }
        } else {
            body_lines.push(line);
        }
    }

    if in_frontmatter {
        // No closing `---` found; treat whole document as body.
        return (BTreeMap::new(), trimmed_bom.trim().to_string());
    }
    (meta, body_lines.join("\n").trim().to_string())
}

fn parse_agent_markdown(
    path: &Path,
    raw: &str,
    plan_dir: &Path,
) -> Result<AgentDefinition, ConfigError> {
    let (meta, body) = split_frontmatter(raw);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom")
        .to_string();
    let name = meta
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| stem.clone());
    let id = name.to_ascii_lowercase();
    let mode = match meta.get("mode").map(String::as_str) {
        Some(m) if !m.is_empty() => AgentMode::parse(m)?,
        _ => AgentMode::Build,
    };
    let kind = match meta.get("kind").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("subagent") => AgentKind::Subagent,
        Some("hidden") => AgentKind::Hidden,
        _ => AgentKind::Primary,
    };
    let hidden = meta
        .get("hidden")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || kind == AgentKind::Hidden;
    let description = meta
        .get("description")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("Custom agent '{name}' loaded from {}", path.display()));
    let temperature = meta
        .get("temperature")
        .and_then(|s| s.parse::<f32>().ok());
    let permissions = match mode {
        AgentMode::Plan => plan_mode_rules(plan_dir),
        AgentMode::Explore => explore_mode_rules(),
        AgentMode::Build => vec![PermissionRule::ask("read", "*.env*")],
    };

    Ok(AgentDefinition {
        id,
        name,
        kind,
        mode,
        description,
        model: meta.get("model").filter(|s| !s.is_empty()).cloned(),
        temperature,
        hidden,
        system_prompt: body,
        unselected_prompt: None,
        permissions,
        source_path: Some(path.to_path_buf()),
    })
}

fn parse_command_markdown(
    path: &Path,
    namespace: &str,
    raw: &str,
) -> Result<DiscoveredCommand, ConfigError> {
    let (meta, body) = split_frontmatter(raw);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("command")
        .to_string();
    let name = meta
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or(stem);
    let description = meta
        .get("description")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("Custom command '/{name}'"));

    Ok(DiscoveredCommand {
        name,
        description,
        template: body,
        agent: meta.get("agent").filter(|s| !s.is_empty()).cloned(),
        model: meta.get("model").filter(|s| !s.is_empty()).cloned(),
        source_namespace: namespace.to_string(),
        source_path: path.to_path_buf(),
    })
}

/// Timeline notice kinds emitted by the agent runtime (including `NoticeKind::Instructions`
/// on live `AGENTS.md` / `CLAUDE.md` discovery or changes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Agent,
    Model,
    Moved,
    Instructions,
    Restart,
    Finished,
    Job,
    Text,
    Idle,
}

/// Discovered `AGENTS.md` or `CLAUDE.md` instruction file with content hash for live reload diffing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredInstructionFile {
    pub file_name: String,
    pub path: PathBuf,
    pub content: String,
    pub sha256: String,
    pub distance_from_cwd: usize,
}

/// Notice event emitted when workspace instructions (`AGENTS.md`/`CLAUDE.md`) change live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNotice {
    pub kind: NoticeKind,
    pub summary: String,
    pub changed_paths: Vec<PathBuf>,
    pub files: Vec<DiscoveredInstructionFile>,
}

/// Discovers `AGENTS.md` and `CLAUDE.md` walking upward from `start_dir` to `stop_at` (plus
/// optional global fallback like `~/.claude/CLAUDE.md`), ordered outermost -> innermost.
pub fn discover_instruction_files(
    start_dir: &Path,
    stop_at: Option<&Path>,
    global_claude_md: Option<&Path>,
) -> Vec<DiscoveredInstructionFile> {
    let canon_start = std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    let canon_stop =
        stop_at.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));

    let mut layers: Vec<Vec<DiscoveredInstructionFile>> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut cursor = Some(canon_start.as_path());
    let mut distance = 0usize;

    while let Some(dir) = cursor {
        if distance > 64 {
            break;
        }
        let mut layer = Vec::new();
        for fname in ["AGENTS.md", "CLAUDE.md"] {
            let cand = dir.join(fname);
            if cand.is_file() {
                let canon = std::fs::canonicalize(&cand).unwrap_or(cand);
                if seen.insert(canon.clone()) {
                    if let Ok(content) = std::fs::read_to_string(&canon) {
                        layer.push(DiscoveredInstructionFile {
                            file_name: fname.to_string(),
                            path: canon,
                            sha256: sha256_hex(content.as_bytes()),
                            content,
                            distance_from_cwd: distance,
                        });
                    }
                }
            }
        }
        if !layer.is_empty() {
            layers.push(layer);
        }
        if let Some(ref stop) = canon_stop {
            if dir == stop.as_path() {
                break;
            }
        }
        cursor = dir.parent();
        distance += 1;
    }

    layers.reverse();
    let mut out: Vec<DiscoveredInstructionFile> = Vec::new();
    if let Some(global_path) = global_claude_md {
        if global_path.is_file() {
            let canon = std::fs::canonicalize(global_path).unwrap_or_else(|_| global_path.to_path_buf());
            if seen.insert(canon.clone()) {
                if let Ok(content) = std::fs::read_to_string(&canon) {
                    out.push(DiscoveredInstructionFile {
                        file_name: "CLAUDE.md".to_string(),
                        path: canon,
                        sha256: sha256_hex(content.as_bytes()),
                        content,
                        distance_from_cwd: usize::MAX,
                    });
                }
            }
        }
    }
    out.extend(layers.into_iter().flatten());
    out
}

/// Stateful live tracker emitting `AgentNotice { kind: NoticeKind::Instructions, .. }`
/// whenever `AGENTS.md` or `CLAUDE.md` files appear, disappear, or change content.
#[derive(Debug, Clone, Default)]
pub struct InstructionDiscoveryTracker {
    last_hashes: BTreeMap<PathBuf, String>,
}

impl InstructionDiscoveryTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scan(
        &mut self,
        start_dir: &Path,
        stop_at: Option<&Path>,
        global_claude_md: Option<&Path>,
    ) -> Option<AgentNotice> {
        let files = discover_instruction_files(start_dir, stop_at, global_claude_md);
        let mut next_hashes = BTreeMap::new();
        let mut changed = Vec::new();

        for file in &files {
            next_hashes.insert(file.path.clone(), file.sha256.clone());
            if self.last_hashes.get(&file.path) != Some(&file.sha256) {
                changed.push(file.path.clone());
            }
        }
        for old_path in self.last_hashes.keys() {
            if !next_hashes.contains_key(old_path) {
                changed.push(old_path.clone());
            }
        }

        if changed.is_empty() {
            return None;
        }
        self.last_hashes = next_hashes;
        let names: Vec<String> = files
            .iter()
            .map(|f| f.file_name.clone())
            .collect();
        Some(AgentNotice {
            kind: NoticeKind::Instructions,
            summary: format!("Loaded workspace instructions: {}", names.join(", ")),
            changed_paths: changed,
            files,
        })
    }
}

/// Precedence layer for `opencode.json` / `opencode.jsonc` configuration files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLayerKind {
    Project,
    Global,
    System,
}

/// Single parsed configuration layer ready for deterministic merging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigLayer {
    pub kind: ConfigLayerKind,
    pub path: PathBuf,
    pub value: Value,
}

/// Strongly typed merged OpenCode runtime configuration (`opencode.json` / `opencode.jsonc`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_accept: Option<bool>,
    #[serde(default)]
    pub instructions: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<PermissionRule>,
    #[serde(default)]
    pub layers_loaded: Vec<ConfigLayerKind>,
    #[serde(default)]
    pub raw: Value,
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas before `}`/`]`
/// while preserving string literals verbatim (including URLs like `"https://..."`).
pub fn strip_jsonc(input: &str, path_label: &str) -> Result<String, ConfigError> {
    let chars: Vec<char> = input.chars().collect();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut line = 1usize;
    let mut in_string = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            no_comments.push(ch);
            if ch == '\n' {
                line += 1;
            }
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            no_comments.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            let start_line = line;
            i += 2;
            let mut closed = false;
            while i + 1 < chars.len() {
                if chars[i] == '\n' {
                    line += 1;
                    no_comments.push('\n');
                }
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(ConfigError::ParseError {
                    path: path_label.to_string(),
                    line: start_line,
                    message: "Unterminated block comment in JSONC".to_string(),
                });
            }
            continue;
        }
        if ch == '\n' {
            line += 1;
        }
        no_comments.push(ch);
        i += 1;
    }

    // Second pass: remove trailing commas before `}` or `]` outside strings.
    let c2: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0usize;
    in_string = false;
    escaped = false;

    while j < c2.len() {
        let ch = c2[j];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            j += 1;
            continue;
        }
        if ch == ',' {
            let mut k = j + 1;
            while k < c2.len() && c2[k].is_whitespace() {
                k += 1;
            }
            if k < c2.len() && (c2[k] == '}' || c2[k] == ']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += 1;
    }
    Ok(out)
}

/// Parses a single `opencode.json` or `opencode.jsonc` string into a JSON object [`Value`].
pub fn parse_opencode_jsonc(raw: &str, path_label: &str) -> Result<Value, ConfigError> {
    let cleaned = strip_jsonc(raw, path_label)?;
    let val: Value = serde_json::from_str(&cleaned).map_err(|e| ConfigError::ParseError {
        path: path_label.to_string(),
        line: e.line(),
        message: e.to_string(),
    })?;
    if !val.is_object() {
        return Err(ConfigError::ValidationError {
            path: path_label.to_string(),
            message: "Top-level opencode.json(c) value must be a JSON object".to_string(),
        });
    }
    Ok(val)
}

/// Loads and merges layered `opencode.json` / `opencode.jsonc` configs enforcing
/// `system > global > project` precedence (system layer wins on conflicts).
pub struct LayeredConfigLoader;

impl LayeredConfigLoader {
    /// Loads `opencode.json` and/or `opencode.jsonc` from optional `system_dir`, `global_dir`,
    /// and `project_dir`, merging with strict `system > global > project` precedence.
    pub fn load_from_dirs(
        system_dir: Option<&Path>,
        global_dir: Option<&Path>,
        project_dir: Option<&Path>,
    ) -> Result<OpenCodeConfig, ConfigError> {
        let mut layers = Vec::new();
        if let Some(dir) = project_dir {
            layers.extend(Self::load_dir_layers(dir, ConfigLayerKind::Project)?);
        }
        if let Some(dir) = global_dir {
            layers.extend(Self::load_dir_layers(dir, ConfigLayerKind::Global)?);
        }
        if let Some(dir) = system_dir {
            layers.extend(Self::load_dir_layers(dir, ConfigLayerKind::System)?);
        }
        Self::merge_layers(&layers)
    }

    fn load_dir_layers(
        dir: &Path,
        kind: ConfigLayerKind,
    ) -> Result<Vec<ConfigLayer>, ConfigError> {
        let mut out = Vec::new();
        // Check `opencode.json`, `opencode.jsonc`, and `.opencode/opencode.json(c)`.
        let candidates = [
            dir.join("opencode.json"),
            dir.join("opencode.jsonc"),
            dir.join(".opencode").join("opencode.json"),
            dir.join(".opencode").join("opencode.jsonc"),
        ];
        for cand in candidates {
            if cand.is_file() {
                let raw = read_utf8_file(&cand)?;
                let value = parse_opencode_jsonc(&raw, &cand.display().to_string())?;
                out.push(ConfigLayer {
                    kind,
                    path: cand,
                    value,
                });
            }
        }
        Ok(out)
    }

    /// Merges explicit config layers enforcing `System > Global > Project` precedence
    /// (sorted by `ConfigLayerKind`: `Project` base -> `Global` overlay -> `System` highest).
    pub fn merge_layers(layers: &[ConfigLayer]) -> Result<OpenCodeConfig, ConfigError> {
        let mut ordered: Vec<&ConfigLayer> = layers.iter().collect();
        ordered.sort_by_key(|layer| layer.kind);

        let mut merged = Value::Object(Map::new());
        let mut layers_loaded = Vec::new();
        let mut merged_permissions: Vec<PermissionRule> = Vec::new();

        for layer in ordered {
            if !layer.value.is_object() {
                return Err(ConfigError::ValidationError {
                    path: layer.path.display().to_string(),
                    message: "Config layer root must be an object".to_string(),
                });
            }
            if let Some(perms_val) = layer.value.get("permissions") {
                let parsed: Vec<PermissionRule> = serde_json::from_value(perms_val.clone())
                    .map_err(|e| ConfigError::ValidationError {
                        path: layer.path.display().to_string(),
                        message: format!("Invalid permissions array: {e}"),
                    })?;
                merged_permissions.extend(parsed);
            }
            deep_merge_json(&mut merged, &layer.value);
            if !layers_loaded.contains(&layer.kind) {
                layers_loaded.push(layer.kind);
            }
        }

        let default_agent = merged
            .get("default_agent")
            .or_else(|| merged.get("agent"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let mode = merged
            .get("mode")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let model = merged
            .get("model")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let theme = merged
            .get("theme")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let auto_accept = merged.get("auto_accept").and_then(Value::as_bool);
        let instructions = merged
            .get("instructions")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        Ok(OpenCodeConfig {
            default_agent,
            mode,
            model,
            theme,
            auto_accept,
            instructions,
            permissions: merged_permissions,
            layers_loaded,
            raw: merged,
        })
    }
}

fn deep_merge_json(target: &mut Value, overlay: &Value) {
    match (target, overlay) {
        (Value::Object(t_map), Value::Object(o_map)) => {
            for (k, v) in o_map {
                if let Some(existing) = t_map.get_mut(k) {
                    deep_merge_json(existing, v);
                } else {
                    t_map.insert(k.clone(), v.clone());
                }
            }
        }
        (dst, src) => {
            *dst = src.clone();
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
