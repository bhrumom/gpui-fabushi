//! Unified `@` Workspace Fuzzy Autocomplete, Dynamic `/` Slash Commands Registry,
//! and `!cmd` Direct Shell Mode Parser (`OC-F33`).
//!
//! Single authoritative implementation shared by `composer/field_autocomplete.rs`,
//! `views/field_autocomplete.rs`, and `CanonicalComposer` (zero duplicate engines):
//! - `@` workspace fuzzy picker over `File`, `Directory`, `Agent`, `Skill`, and `Session`
//!   backed by [`opencode_core::fuzzy_score`], ignoring `".git"`, `"target"`, `"node_modules"`,
//!   and rejecting path traversal (`Component::ParentDir` / symlink escape outside root).
//! - Dynamic `/` commands registry unifying Fabushi built-in commands (`/btw`, `/goal`,
//!   `/fork`, `/revert`, `/unrevert`, `/export`, `/share`, `/connect`, `/usage`, `/billing`,
//!   etc.), `.fabushi/commands/*.md` & `.opencode/commands/*.md` Markdown discovery with
//!   defensive frontmatter parsing (never panics or drops built-ins on invalid frontmatter),
//!   and MCP prompt commands.
//! - `!cmd` direct shell mode detector and structured [`ShellExecOutcome`] taxonomy
//!   distinguishing `Exited { exit_code }`, `TimedOut`, and `Killed`.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

use opencode_core::fuzzy_score;

/// Directories excluded from `@` workspace file/directory scanning.
pub const WORKSPACE_IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".hg",
    ".svn",
    "__pycache__",
    ".next",
    "dist",
];

/// Maximum depth and entry count bounded during interactive workspace indexing.
pub const DEFAULT_WORKSPACE_SCAN_MAX_DEPTH: usize = 6;
pub const DEFAULT_WORKSPACE_SCAN_MAX_ENTRIES: usize = 2_000;
/// Default timeout for `!cmd` direct shell execution (30 seconds).
pub const DEFAULT_DIRECT_SHELL_TIMEOUT_MS: u64 = 30_000;

/// Kind of `@` workspace autocomplete target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MentionKind {
    File,
    Directory,
    Agent,
    Skill,
    Session,
}

impl MentionKind {
    pub const fn badge_label(&self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::File, true) => "文件",
            (Self::File, false) => "FILE",
            (Self::Directory, true) => "目录",
            (Self::Directory, false) => "DIR",
            (Self::Agent, true) => "智能体",
            (Self::Agent, false) => "AGENT",
            (Self::Skill, true) => "技能",
            (Self::Skill, false) => "SKILL",
            (Self::Session, true) => "会话",
            (Self::Session, false) => "SESSION",
        }
    }

    pub const fn badge_color(&self) -> u32 {
        match self {
            Self::File => 0x2AABEE,
            Self::Directory => 0x27AE60,
            Self::Agent => 0x9B51E0,
            Self::Skill => 0xE67E22,
            Self::Session => 0x5C7CFA,
        }
    }

    pub const fn prefix_token(&self) -> &'static str {
        match self {
            Self::File => "@file:",
            Self::Directory => "@dir:",
            Self::Agent => "@agent:",
            Self::Skill => "@skill:",
            Self::Session => "@session:",
        }
    }
}

/// Candidate entry surfaced by the `@` workspace fuzzy picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMention {
    pub kind: MentionKind,
    pub label: String,
    pub insert_token: String,
    pub detail: String,
    pub relative_path: Option<String>,
}

impl WorkspaceMention {
    pub fn file(rel_path: impl Into<String>) -> Self {
        let rel = rel_path.into();
        let insert_token = format!("@file:{rel}");
        Self {
            kind: MentionKind::File,
            label: rel.clone(),
            insert_token,
            detail: "Workspace file".to_string(),
            relative_path: Some(rel),
        }
    }

    pub fn directory(rel_path: impl Into<String>) -> Self {
        let rel = rel_path.into();
        let insert_token = format!("@dir:{rel}");
        Self {
            kind: MentionKind::Directory,
            label: rel.clone(),
            insert_token,
            detail: "Workspace directory".to_string(),
            relative_path: Some(rel),
        }
    }

    pub fn agent(name: impl Into<String>, detail: impl Into<String>) -> Self {
        let n = name.into();
        let insert_token = format!("@agent:{n}");
        Self {
            kind: MentionKind::Agent,
            label: n,
            insert_token,
            detail: detail.into(),
            relative_path: None,
        }
    }

    pub fn skill(name: impl Into<String>, detail: impl Into<String>) -> Self {
        let n = name.into();
        let insert_token = format!("@skill:{n}");
        Self {
            kind: MentionKind::Skill,
            label: n,
            insert_token,
            detail: detail.into(),
            relative_path: None,
        }
    }

    pub fn session(id: impl Into<String>, title: impl Into<String>) -> Self {
        let sid = id.into();
        let insert_token = format!("@session:{sid}");
        Self {
            kind: MentionKind::Session,
            label: title.into(),
            insert_token,
            detail: sid,
            relative_path: None,
        }
    }
}

/// Ranked fuzzy match returned by [`WorkspaceMentionProvider::search_fuzzy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMentionMatch {
    pub item: WorkspaceMention,
    pub score: i32,
    pub matched_indices: Vec<usize>,
}

/// Returns `true` if `dir_name` belongs to the workspace scan ignore list.
pub fn is_ignored_workspace_dir(dir_name: &str) -> bool {
    WORKSPACE_IGNORED_DIRS
        .iter()
        .any(|ignored| dir_name.eq_ignore_ascii_case(ignored))
}

/// Validates that `candidate` stays strictly within `workspace_root`, rejecting
/// `..` (`Component::ParentDir`) segments and symlinks resolving outside root.
pub fn validate_workspace_relative_path(workspace_root: &Path, candidate: &Path) -> Option<PathBuf> {
    if candidate
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return None;
    }
    let canonical_root = fs::canonicalize(workspace_root).ok()?;
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workspace_root.join(candidate)
    };
    let canonical_target = fs::canonicalize(&joined).ok()?;
    if !canonical_target.starts_with(&canonical_root) {
        return None;
    }
    let rel = canonical_target.strip_prefix(&canonical_root).ok()?;
    if rel
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return None;
    }
    Some(rel.to_path_buf())
}

/// Unified `@` workspace fuzzy mention provider (`File`, `Directory`, `Agent`, `Skill`, `Session`).
#[derive(Debug, Clone)]
pub struct WorkspaceMentionProvider {
    pub workspace_root: Option<PathBuf>,
    pub files_and_dirs: Vec<WorkspaceMention>,
    pub agents: Vec<WorkspaceMention>,
    pub skills: Vec<WorkspaceMention>,
    pub sessions: Vec<WorkspaceMention>,
    pub max_depth: usize,
    pub max_entries: usize,
}

impl Default for WorkspaceMentionProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceMentionProvider {
    pub fn new() -> Self {
        Self {
            workspace_root: None,
            files_and_dirs: Vec::new(),
            agents: default_builtin_agent_mentions(),
            skills: Vec::new(),
            sessions: Vec::new(),
            max_depth: DEFAULT_WORKSPACE_SCAN_MAX_DEPTH,
            max_entries: DEFAULT_WORKSPACE_SCAN_MAX_ENTRIES,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files_and_dirs.is_empty()
            && self.agents.is_empty()
            && self.skills.is_empty()
            && self.sessions.is_empty()
    }

    pub fn has_workspace_files(&self) -> bool {
        !self.files_and_dirs.is_empty()
    }

    pub fn set_agents(&mut self, agents: Vec<WorkspaceMention>) {
        self.agents = agents;
    }

    pub fn set_skills(&mut self, skills: Vec<WorkspaceMention>) {
        self.skills = skills;
    }

    pub fn set_sessions(&mut self, sessions: Vec<WorkspaceMention>) {
        self.sessions = sessions;
    }

    /// Scans `root` with BFS bounded by `max_depth`/`max_entries`, skipping
    /// `".git"`, `"target"`, `"node_modules"`, and blocking path traversal outside `root`.
    pub fn scan_workspace(&mut self, root: impl Into<PathBuf>) -> usize {
        let root_path = root.into();
        self.workspace_root = Some(root_path.clone());
        self.files_and_dirs.clear();

        let Ok(canonical_root) = fs::canonicalize(&root_path) else {
            return 0;
        };

        let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
        visited_dirs.insert(canonical_root.clone());
        let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
        queue.push_back((canonical_root.clone(), 0));

        let mut discovered_agents = default_builtin_agent_mentions();
        let mut discovered_skills: Vec<WorkspaceMention> = Vec::new();

        while let Some((dir, depth)) = queue.pop_front() {
            if self.files_and_dirs.len() >= self.max_entries {
                break;
            }
            let Ok(read_dir) = fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
            entries.sort_by_key(|e| e.file_name());

            for entry in entries {
                if self.files_and_dirs.len() >= self.max_entries {
                    break;
                }
                let file_name = entry.file_name().to_string_lossy().to_string();
                let entry_path = entry.path();
                let Some(rel_path) = validate_workspace_relative_path(&canonical_root, &entry_path)
                else {
                    continue;
                };
                let rel_str = rel_path.to_string_lossy().replace('\\', "/");
                let Ok(meta) = fs::metadata(&entry_path) else {
                    continue;
                };

                if meta.is_dir() {
                    if is_ignored_workspace_dir(&file_name) {
                        continue;
                    }
                    if !rel_str.is_empty() {
                        self.files_and_dirs
                            .push(WorkspaceMention::directory(rel_str.clone()));
                    }
                    if depth < self.max_depth {
                        if let Ok(canon_sub) = fs::canonicalize(&entry_path) {
                            if canon_sub.starts_with(&canonical_root)
                                && visited_dirs.insert(canon_sub.clone())
                            {
                                queue.push_back((canon_sub, depth + 1));
                            }
                        }
                    }
                } else if meta.is_file() {
                    self.files_and_dirs.push(WorkspaceMention::file(rel_str.clone()));
                    if file_name.eq_ignore_ascii_case("SKILL.md") {
                        if let Some(parent_name) = rel_path
                            .parent()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                        {
                            discovered_skills.push(WorkspaceMention::skill(
                                parent_name,
                                format!("Workspace skill ({rel_str})"),
                            ));
                        }
                    }
                }
            }
        }

        // Also discover custom workspace agents from `.fabushi/agents/*.md` and `.opencode/agents/*.md`.
        for rel_dir in [".fabushi/agents", ".opencode/agents"] {
            let dir_path = canonical_root.join(rel_dir);
            if let Ok(entries) = fs::read_dir(&dir_path) {
                for entry in entries.filter_map(Result::ok) {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("md") {
                        continue;
                    }
                    if validate_workspace_relative_path(&canonical_root, &path).is_none() {
                        continue;
                    }
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if !discovered_agents
                            .iter()
                            .any(|a| a.label.eq_ignore_ascii_case(stem))
                        {
                            discovered_agents.push(WorkspaceMention::agent(
                                stem.to_string(),
                                format!("Custom workspace agent ({rel_dir}/{stem}.md)"),
                            ));
                        }
                    }
                }
            }
        }

        self.agents = discovered_agents;
        if !discovered_skills.is_empty() {
            self.skills = discovered_skills;
        }
        self.files_and_dirs.len()
    }

    /// Fuzzy-ranks `@` workspace candidates across `File`, `Directory`, `Agent`, `Skill`, `Session`.
    /// Supports optional explicit prefixes (`file:`, `dir:`, `agent:`, `skill:`, `session:`).
    pub fn search_fuzzy(&self, raw_query: &str, limit: usize) -> Vec<WorkspaceMentionMatch> {
        let trimmed = raw_query.trim().trim_start_matches('@');
        let (kind_filter, query) = if let Some(rest) = trimmed.strip_prefix("file:") {
            (Some(MentionKind::File), rest)
        } else if let Some(rest) = trimmed.strip_prefix("dir:") {
            (Some(MentionKind::Directory), rest)
        } else if let Some(rest) = trimmed.strip_prefix("agent:") {
            (Some(MentionKind::Agent), rest)
        } else if let Some(rest) = trimmed.strip_prefix("skill:") {
            (Some(MentionKind::Skill), rest)
        } else if let Some(rest) = trimmed.strip_prefix("session:") {
            (Some(MentionKind::Session), rest)
        } else {
            (None, trimmed)
        };

        let all_candidates = self
            .agents
            .iter()
            .chain(self.skills.iter())
            .chain(self.sessions.iter())
            .chain(self.files_and_dirs.iter());

        let mut matches = Vec::new();
        for item in all_candidates {
            if let Some(expected_kind) = kind_filter {
                if item.kind != expected_kind {
                    continue;
                }
            }
            if query.is_empty() {
                matches.push(WorkspaceMentionMatch {
                    item: item.clone(),
                    score: 0,
                    matched_indices: Vec::new(),
                });
                continue;
            }
            let primary = fuzzy_score(query, &item.label);
            let token_match = fuzzy_score(query, &item.insert_token).map(|(s, idx)| (s - 25, idx));
            let detail_match = fuzzy_score(query, &item.detail).map(|(s, idx)| (s - 100, idx));
            let best = [primary, token_match, detail_match]
                .into_iter()
                .flatten()
                .max_by_key(|(s, _)| *s);
            if let Some((score, matched_indices)) = best {
                matches.push(WorkspaceMentionMatch {
                    item: item.clone(),
                    score,
                    matched_indices,
                });
            }
        }

        matches.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.item.kind.cmp(&b.item.kind))
                .then_with(|| a.item.label.cmp(&b.item.label))
        });
        if limit > 0 && matches.len() > limit {
            matches.truncate(limit);
        }
        matches
    }
}

fn default_builtin_agent_mentions() -> Vec<WorkspaceMention> {
    vec![
        WorkspaceMention::agent("build", "Primary Build agent — full workspace editing"),
        WorkspaceMention::agent("plan", "Primary Plan agent — read-only planning mode"),
        WorkspaceMention::agent("explore", "Primary Explore agent — fast codebase research"),
        WorkspaceMention::agent("general", "General subagent for parallel tasks"),
    ]
}

// ---------------------------------------------------------------------------
// Unified Dynamic `/` Slash Commands Registry
// ---------------------------------------------------------------------------

/// Origin of a slash command in [`DynamicSlashRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlashCommandSource {
    Builtin,
    WorkspaceMarkdown,
    McpPrompt,
}

/// MCP prompt specification bridged into the unified `/` command registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPromptSpec {
    pub server: String,
    pub name: String,
    pub description: String,
    pub accepts_args: bool,
}

/// Unified slash command descriptor across built-ins, workspace `.md` files, and MCP prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicSlashCommand {
    pub name: String,
    pub slash_name: String,
    pub aliases: Vec<String>,
    pub syntax: String,
    pub category: String,
    pub description: String,
    pub accepts_args: bool,
    pub source: SlashCommandSource,
    pub template_body: Option<String>,
    pub source_path: Option<PathBuf>,
    pub mcp_server: Option<String>,
}

/// Built-in Fabushi slash commands (unified single registry including `/btw`, `/goal`,
/// `/fork`, `/revert`, `/unrevert`, `/export`, `/share`, `/connect`, `/usage`, `/billing`).
pub const FABUSHI_BUILTIN_SLASH_COMMANDS: &[(&str, &[&str], &str, &str, &str, bool)] = &[
    ("help", &["h", "?"], "/help [command]", "Session", "List Fabushi slash commands & help", true),
    ("new", &["reset"], "/new [title]", "Session", "Start a new Fabushi agent session", true),
    ("clear", &[], "/clear", "Session", "Clear messages in the active session", false),
    ("compact", &["compress"], "/compact [focus]", "Session", "Compress conversation context window", true),
    ("btw", &[], "/btw <question>", "Workflow & Automation", "Ask an isolated one-shot side question", true),
    ("goal", &[], "/goal <objective|pause|resume|clear>", "Workflow & Automation", "Run autonomous multi-step /goal judge loop", true),
    ("fork", &["branch"], "/fork [message_id]", "Session", "Fork current Fabushi session from a turn", true),
    ("revert", &["undo"], "/revert [message_id]", "Safety & Control", "Staged revert to a previous snapshot", true),
    ("unrevert", &["redo"], "/unrevert", "Safety & Control", "Redo / restore the last staged revert", false),
    ("rollback", &[], "/rollback [steps]", "Safety & Control", "Rollback file checkpoints from recent turns", true),
    ("branches", &[], "/branches", "Session", "List all branches in current session", false),
    ("checkout", &[], "/checkout <branch>", "Session", "Switch to an existing session branch", true),
    ("search", &[], "/search <query>", "Inspection & Export", "Search across past Fabushi sessions", true),
    ("history", &[], "/history [limit]", "Inspection & Export", "Show current session message history", true),
    ("sessions", &[], "/sessions", "Session", "List recent Fabushi sessions", false),
    ("export", &["save"], "/export [json|markdown]", "Inspection & Export", "Export self-contained session JSON", true),
    ("share", &[], "/share [unshare]", "Inspection & Export", "Create secret-redacted read-only share snapshot", true),
    ("connect", &[], "/connect [provider]", "Model & Provider", "Open Fabushi Connect Provider modal", true),
    ("usage", &["cost"], "/usage", "Account & Billing", "Show Fabushi usage windows, quotas & cost", false),
    ("billing", &["plan"], "/billing", "Account & Billing", "Open Fabushi Subscription & Billing center", false),
    ("mode", &[], "/mode <build|plan|explore>", "Modes & UI", "Switch active Fabushi agent mode", true),
    ("insights", &[], "/insights [days]", "Inspection & Export", "Show workspace productivity & tool insights", true),
    ("status", &[], "/status", "Inspection & Export", "Show Fabushi runtime health & active config", false),
    ("doctor", &[], "/doctor", "Inspection & Export", "Run Fabushi diagnostics & provider checks", false),
    ("model", &[], "/model <name>", "Model & Provider", "Switch active LLM model", true),
    ("provider", &[], "/provider <id>", "Model & Provider", "Switch active provider / fallback chain", true),
    ("api-mode", &[], "/api-mode <mode>", "Model & Provider", "Select API transport mode", true),
    ("toolsets", &[], "/toolsets [preset|toggle]", "Tools & Skills", "Inspect or toggle Fabushi toolsets", true),
    ("tools", &[], "/tools", "Tools & Skills", "List active tools in current session", false),
    ("skills", &[], "/skills [filter]", "Tools & Skills", "Browse installed SKILL.md skills", true),
    ("skill", &[], "/skill <view|create|enable|disable> <name>", "Tools & Skills", "Inspect or manage a specific SKILL.md", true),
    ("learn", &[], "/learn <skill_name>", "Tools & Skills", "Extract reusable skill from current session", true),
    ("memory", &[], "/memory [add|replace|remove|clear]", "Memory & Persona", "View or edit MEMORY.md bounded facts", true),
    ("soul", &[], "/soul [prompt]", "Memory & Persona", "Inspect or update SOUL.md persona", true),
    ("user", &[], "/user [facts]", "Memory & Persona", "View or edit USER.md profile memory", true),
    ("reload-memory", &[], "/reload-memory", "Memory & Persona", "Refresh frozen session memory snapshot", false),
    ("honcho", &[], "/honcho [query|on|off]", "Memory & Persona", "Query or toggle dialectic memory", true),
    ("cron", &["jobs"], "/cron [list|create|run|delete]", "Workflow & Automation", "Manage scheduled automations", true),
    ("heartbeat", &[], "/heartbeat [on|off|secs]", "Workflow & Automation", "Configure periodic heartbeat check-ins", true),
    ("kanban", &["board"], "/kanban [board|add|move]", "Workflow & Automation", "Open or manage Kanban task board", true),
    ("moa", &[], "/moa <prompt>", "Workflow & Automation", "Mixture-of-Agents multi-model synthesis", true),
    ("approve", &[], "/approve <id> [once|always]", "Safety & Control", "Approve a pending permission request", true),
    ("deny", &[], "/deny <id> [reason]", "Safety & Control", "Deny a pending permission request", true),
    ("yolo", &[], "/yolo [on|off]", "Safety & Control", "Toggle auto-accept for eligible tools", true),
    ("permissions", &[], "/permissions", "Safety & Control", "Show pending approvals & permission rules", false),
    ("queue", &[], "/queue <prompt>", "Safety & Control", "Queue follow-up prompt after active turn", true),
    ("steer", &[], "/steer <guidance>", "Safety & Control", "Steer active agent turn mid-flight", true),
    ("interrupt", &["stop"], "/interrupt", "Safety & Control", "Interrupt current agent turn or voice", false),
    ("voice", &["talk"], "/talk", "Modes & UI", "Launch full-duplex AI Talk Mode", false),
    ("computer", &[], "/computer", "Modes & UI", "Open Remote Computer Workbench", false),
    ("browser", &[], "/browser [url]", "Modes & UI", "Inspect or control browser automation", true),
    ("mcp", &[], "/mcp [status|call]", "Tools & Skills", "Inspect connected MCP servers & tools", true),
    ("diff", &[], "/diff", "Inspection & Export", "Show workspace git diff summary", false),
    ("context", &[], "/context", "Inspection & Export", "Show context budget & @file/@dir bindings", false),
    ("verbose", &[], "/verbose [on|off]", "Modes & UI", "Toggle verbose tool call streaming", true),
    ("reasoning", &[], "/reasoning [on|off|budget]", "Model & Provider", "Configure chain-of-thought reasoning", true),
    ("debug", &[], "/debug [on|off]", "Inspection & Export", "Toggle raw turn debug telemetry", true),
    ("config", &[], "/config", "Modes & UI", "Open Fabushi workspace configuration", false),
    ("version", &[], "/version", "Inspection & Export", "Print Fabushi engine build info", false),
];

/// Returns the canonical built-in Fabushi slash commands.
pub fn builtin_slash_commands() -> Vec<DynamicSlashCommand> {
    let mut out = Vec::with_capacity(FABUSHI_BUILTIN_SLASH_COMMANDS.len() + 16);
    for (name, aliases, syntax, cat, desc, accepts_args) in FABUSHI_BUILTIN_SLASH_COMMANDS {
        out.push(DynamicSlashCommand {
            name: (*name).to_string(),
            slash_name: format!("/{name}"),
            aliases: aliases.iter().map(|a| (*a).to_string()).collect(),
            syntax: (*syntax).to_string(),
            category: (*cat).to_string(),
            description: (*desc).to_string(),
            accepts_args: *accepts_args,
            source: SlashCommandSource::Builtin,
            template_body: None,
            source_path: None,
            mcp_server: None,
        });
    }
    out
}

/// Defensively splits optional YAML-style `---` frontmatter from a Markdown file.
/// Never panics on unclosed or malformed frontmatter; falls back cleanly to `(None, raw)`.
pub fn parse_defensive_frontmatter(raw: &str) -> (Option<BTreeMap<String, String>>, String) {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim_start_matches('\u{feff}');
    if !trimmed.starts_with("---\n") && trimmed != "---" {
        return (None, trimmed.to_string());
    }
    let after_open = &trimmed[3..].trim_start_matches('\n');
    let mut meta = BTreeMap::new();
    let mut closing_offset: Option<usize> = None;
    let mut cursor = 0usize;

    for line in after_open.split('\n') {
        let line_len = line.len();
        if line.trim() == "---" {
            closing_offset = Some(cursor + line_len);
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() && !val.is_empty() {
                meta.insert(key, val);
            }
        }
        cursor = cursor.saturating_add(line_len + 1);
    }

    let Some(end_off) = closing_offset else {
        // Malformed / unclosed frontmatter: gracefully fall back to treating file as body.
        return (None, trimmed.to_string());
    };
    let body = after_open
        .get(end_off..)
        .map(|s| s.trim_start_matches('\n').to_string())
        .unwrap_or_default();
    (Some(meta), body)
}

/// Parses a single `.md` command template into a [`DynamicSlashCommand`] without panicking.
pub fn parse_command_markdown(stem: &str, raw: &str, path: PathBuf) -> Option<DynamicSlashCommand> {
    let clean_name: String = stem
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if clean_name.is_empty() {
        return None;
    }

    let (frontmatter_opt, body) = parse_defensive_frontmatter(raw);
    let fallback_desc = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Custom workspace command".to_string());

    let description = frontmatter_opt
        .as_ref()
        .and_then(|m| m.get("description").cloned())
        .unwrap_or(fallback_desc);
    let category = frontmatter_opt
        .as_ref()
        .and_then(|m| m.get("category").cloned())
        .unwrap_or_else(|| "Workspace".to_string());
    let syntax = frontmatter_opt
        .as_ref()
        .and_then(|m| m.get("syntax").cloned())
        .unwrap_or_else(|| format!("/{clean_name} [args]"));
    let aliases = frontmatter_opt
        .as_ref()
        .and_then(|m| m.get("aliases"))
        .map(|raw_aliases| {
            raw_aliases
                .trim_matches(|c| matches!(c, '[' | ']'))
                .split(',')
                .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let accepts_args = frontmatter_opt
        .as_ref()
        .and_then(|m| m.get("accepts_args").or_else(|| m.get("args")))
        .map(|v| !matches!(v.to_ascii_lowercase().as_str(), "false" | "0" | "no"))
        .unwrap_or(true);

    Some(DynamicSlashCommand {
        slash_name: format!("/{clean_name}"),
        name: clean_name,
        aliases,
        syntax,
        category,
        description,
        accepts_args,
        source: SlashCommandSource::WorkspaceMarkdown,
        template_body: Some(body),
        source_path: Some(path),
        mcp_server: None,
    })
}

/// Discovers custom workspace Markdown commands under `.fabushi/commands/*.md`
/// and `.opencode/commands/*.md` safely within `workspace_root`.
pub fn discover_workspace_commands(workspace_root: &Path) -> Vec<DynamicSlashCommand> {
    let mut discovered = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for rel_dir in [".fabushi/commands", ".opencode/commands"] {
        let dir = workspace_root.join(rel_dir);
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if validate_workspace_relative_path(workspace_root, &path).is_none() {
                continue;
            }
            let Some(stem) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(cmd) = parse_command_markdown(&stem, &raw, path) {
                let key = cmd.name.to_ascii_lowercase();
                if seen_names.insert(key) {
                    discovered.push(cmd);
                }
            }
        }
    }
    discovered
}

/// Single unified slash command registry merging built-in Fabushi commands,
/// workspace Markdown commands, and MCP prompts.
#[derive(Debug, Clone)]
pub struct DynamicSlashRegistry {
    builtins: Vec<DynamicSlashCommand>,
    workspace_commands: Vec<DynamicSlashCommand>,
    mcp_commands: Vec<DynamicSlashCommand>,
}

impl Default for DynamicSlashRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicSlashRegistry {
    pub fn new() -> Self {
        Self {
            builtins: builtin_slash_commands(),
            workspace_commands: Vec::new(),
            mcp_commands: Vec::new(),
        }
    }

    /// Discovers `.fabushi/commands/*.md` and `.opencode/commands/*.md` while
    /// strictly retaining all built-in commands even if custom files are invalid.
    pub fn discover_commands(&mut self, workspace_root: &Path) -> usize {
        self.workspace_commands = discover_workspace_commands(workspace_root);
        self.workspace_commands.len()
    }

    /// Registers MCP prompts into the unified `/` command registry.
    pub fn set_mcp_prompts(&mut self, prompts: Vec<McpPromptSpec>) {
        self.mcp_commands = prompts
            .into_iter()
            .filter_map(|p| {
                let name = p.name.trim().trim_start_matches('/').to_string();
                let server = p.server.trim().to_string();
                if name.is_empty() {
                    return None;
                }
                let full_name = if server.is_empty() {
                    name.clone()
                } else {
                    format!("mcp:{server}:{name}")
                };
                let desc = if p.description.trim().is_empty() {
                    format!("MCP prompt from {server}")
                } else {
                    p.description.trim().to_string()
                };
                Some(DynamicSlashCommand {
                    slash_name: format!("/{full_name}"),
                    syntax: if p.accepts_args {
                        format!("/{full_name} [args]")
                    } else {
                        format!("/{full_name}")
                    },
                    name: full_name,
                    aliases: vec![name],
                    category: "MCP".to_string(),
                    description: desc,
                    accepts_args: p.accepts_args,
                    source: SlashCommandSource::McpPrompt,
                    template_body: None,
                    source_path: None,
                    mcp_server: Some(server),
                })
            })
            .collect();
    }

    /// Returns all active commands (built-ins + workspace Markdown + MCP prompts).
    pub fn all_commands(&self) -> Vec<DynamicSlashCommand> {
        let mut out = Vec::with_capacity(
            self.builtins.len() + self.workspace_commands.len() + self.mcp_commands.len(),
        );
        out.extend(self.builtins.iter().cloned());
        out.extend(self.workspace_commands.iter().cloned());
        out.extend(self.mcp_commands.iter().cloned());
        out
    }

    /// Fuzzy-searches across all commands by name, aliases, category, and description.
    pub fn search_fuzzy(&self, raw_query: &str, limit: usize) -> Vec<(DynamicSlashCommand, i32)> {
        let q = raw_query.trim().trim_start_matches('/');
        let all = self.all_commands();
        let mut ranked = Vec::with_capacity(all.len());

        for cmd in all {
            if q.is_empty() {
                ranked.push((cmd, 0));
                continue;
            }
            let mut best: Option<i32> = fuzzy_score(q, &cmd.name).map(|(s, _)| s + 200);
            for alias in &cmd.aliases {
                if let Some((s, _)) = fuzzy_score(q, alias) {
                    let adj = s + 120;
                    if best.is_none_or(|b| adj > b) {
                        best = Some(adj);
                    }
                }
            }
            if let Some((s, _)) = fuzzy_score(q, &cmd.description) {
                let adj = s - 80;
                if best.is_none_or(|b| adj > b) {
                    best = Some(adj);
                }
            }
            if let Some((s, _)) = fuzzy_score(q, &cmd.category) {
                let adj = s - 120;
                if best.is_none_or(|b| adj > b) {
                    best = Some(adj);
                }
            }
            if let Some(score) = best {
                ranked.push((cmd, score));
            }
        }

        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
        if limit > 0 && ranked.len() > limit {
            ranked.truncate(limit);
        }
        ranked
    }
}

// ---------------------------------------------------------------------------
// `!cmd` Direct Shell Mode Parser & Structured Execution Outcomes
// ---------------------------------------------------------------------------

/// Operating mode of the composer input buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PromptMode {
    #[default]
    Chat,
    DirectShell,
}

/// Parsed `!cmd` direct shell invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDirectShell {
    pub command: String,
    pub raw_input: String,
}

/// Outbound `!cmd` direct shell execution request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectShellRequest {
    pub command: String,
    pub working_dir: Option<PathBuf>,
    pub timeout_ms: u64,
}

/// Structured outcome taxonomy for `!cmd` direct shell commands cleanly
/// distinguishing `Exited` (0 or non-zero `exit_code`), `TimedOut`, and `Killed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellExecOutcome {
    Exited {
        exit_code: i32,
        stdout_preview: String,
        stderr_preview: String,
    },
    TimedOut {
        timeout_ms: u64,
        partial_output: String,
    },
    Killed {
        signal: Option<i32>,
        reason: String,
    },
}

impl ShellExecOutcome {
    pub const fn is_success(&self) -> bool {
        matches!(self, Self::Exited { exit_code: 0, .. })
    }

    pub fn status_badge(&self, is_zh: bool) -> String {
        match self {
            Self::Exited { exit_code: 0, .. } => {
                if is_zh {
                    "已退出 (0)".to_string()
                } else {
                    "exited (0)".to_string()
                }
            }
            Self::Exited { exit_code, .. } => {
                if is_zh {
                    format!("非零退出 ({exit_code})")
                } else {
                    format!("exited ({exit_code})")
                }
            }
            Self::TimedOut { timeout_ms, .. } => {
                let secs = timeout_ms.div_ceil(1_000);
                if is_zh {
                    format!("超时 ({secs}s)")
                } else {
                    format!("timed out ({secs}s)")
                }
            }
            Self::Killed { signal, .. } => match (signal, is_zh) {
                (Some(sig), true) => format!("已终止 (信号 {sig})"),
                (Some(sig), false) => format!("killed (signal {sig})"),
                (None, true) => "已终止".to_string(),
                (None, false) => "killed".to_string(),
            },
        }
    }
}

/// Detects whether composer text is currently in `!cmd` direct shell mode.
pub fn detect_prompt_mode(input: &str) -> PromptMode {
    if input.trim_start().starts_with('!') {
        PromptMode::DirectShell
    } else {
        PromptMode::Chat
    }
}

/// Parses a `!cmd` direct shell submission, returning `None` if input does not
/// start with `!` or has no executable command after `!`.
pub fn parse_direct_shell_input(input: &str) -> Option<ParsedDirectShell> {
    let trimmed_start = input.trim_start();
    let rest = trimmed_start.strip_prefix('!')?;
    let cmd = rest.trim();
    if cmd.is_empty() {
        return None;
    }
    Some(ParsedDirectShell {
        command: cmd.to_string(),
        raw_input: input.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn workspace_mention_ignores_build_dirs_and_blocks_traversal() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for rel in [
            ".git/HEAD",
            "target/debug/bin",
            "node_modules/pkg/index.js",
            "src/lib.rs",
            "src/composer/mod.rs",
            ".fabushi/agents/reviewer.md",
        ] {
            let fp = root.join(rel);
            if let Some(parent) = fp.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(&fp, "ok").expect("write");
        }

        let mut provider = WorkspaceMentionProvider::new();
        let count = provider.scan_workspace(root);
        assert!(count >= 2);
        let paths: Vec<String> = provider
            .files_and_dirs
            .iter()
            .filter_map(|m| m.relative_path.clone())
            .collect();
        assert!(paths.iter().any(|p| p == "src/lib.rs"));
        assert!(!paths.iter().any(|p| p.contains(".git")));
        assert!(!paths.iter().any(|p| p.contains("target")));
        assert!(!paths.iter().any(|p| p.contains("node_modules")));

        // Traversal attempt via ParentDir must be rejected
        assert!(validate_workspace_relative_path(root, Path::new("../../etc/passwd")).is_none());

        // Fuzzy search ranks files, dirs, agents, skills, and sessions cleanly
        provider.set_skills(vec![WorkspaceMention::skill("rust-audit", "Audit Rust code")]);
        provider.set_sessions(vec![WorkspaceMention::session("s_42", "Release Sprint")]);

        let file_hits = provider.search_fuzzy("slr", 10);
        assert!(file_hits
            .iter()
            .any(|m| m.item.kind == MentionKind::File && m.item.label == "src/lib.rs"));
        let agent_hits = provider.search_fuzzy("agent:rev", 10);
        assert!(agent_hits
            .iter()
            .any(|m| m.item.kind == MentionKind::Agent && m.item.label == "reviewer"));
        let skill_hits = provider.search_fuzzy("skill:audit", 10);
        assert!(skill_hits
            .iter()
            .any(|m| m.item.kind == MentionKind::Skill && m.item.label == "rust-audit"));
        let sess_hits = provider.search_fuzzy("session:sprint", 10);
        assert!(sess_hits
            .iter()
            .any(|m| m.item.kind == MentionKind::Session && m.item.detail == "s_42"));
    }

    #[std::prelude::v1::test]
    fn dynamic_slash_loader_tolerates_invalid_frontmatter_and_keeps_builtins() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let oc_dir = root.join(".opencode/commands");
        let fb_dir = root.join(".fabushi/commands");
        fs::create_dir_all(&oc_dir).expect("mkdir .opencode");
        fs::create_dir_all(&fb_dir).expect("mkdir .fabushi");

        fs::write(
            oc_dir.join("audit.md"),
            "---\ndescription: Run workspace audit\ncategory: Security\n---\nAudit files.",
        )
        .expect("write audit.md");
        // Unclosed / broken frontmatter must not panic or drop built-ins
        fs::write(
            fb_dir.join("broken.md"),
            "---\ndescription: unclosed frontmatter without terminator\njust body text",
        )
        .expect("write broken.md");

        let mut reg = DynamicSlashRegistry::new();
        let discovered = reg.discover_commands(root);
        assert_eq!(discovered, 2);
        reg.set_mcp_prompts(vec![McpPromptSpec {
            server: "github".to_string(),
            name: "review-pr".to_string(),
            description: "Review pull request".to_string(),
            accepts_args: true,
        }]);

        let all = reg.all_commands();
        for required_builtin in [
            "btw", "goal", "fork", "revert", "unrevert", "export", "share", "connect", "usage",
            "billing",
        ] {
            assert!(
                all.iter().any(|c| c.name == required_builtin),
                "missing builtin /{required_builtin}"
            );
        }
        assert!(all.iter().any(|c| c.name == "audit" && c.description == "Run workspace audit"));
        assert!(all.iter().any(|c| c.name == "broken"));
        assert!(all.iter().any(|c| c.source == SlashCommandSource::McpPrompt));
    }

    #[std::prelude::v1::test]
    fn direct_shell_parser_and_outcome_taxonomy() {
        assert_eq!(detect_prompt_mode("hello"), PromptMode::Chat);
        assert_eq!(detect_prompt_mode("!"), PromptMode::DirectShell);
        assert_eq!(detect_prompt_mode("  !cargo check"), PromptMode::DirectShell);
        assert!(parse_direct_shell_input("!   ").is_none());
        let parsed = parse_direct_shell_input("!git status --short").expect("parsed");
        assert_eq!(parsed.command, "git status --short");

        let ok = ShellExecOutcome::Exited {
            exit_code: 0,
            stdout_preview: "clean".into(),
            stderr_preview: String::new(),
        };
        let fail = ShellExecOutcome::Exited {
            exit_code: 2,
            stdout_preview: String::new(),
            stderr_preview: "err".into(),
        };
        let timeout = ShellExecOutcome::TimedOut {
            timeout_ms: 30_000,
            partial_output: String::new(),
        };
        let killed = ShellExecOutcome::Killed {
            signal: Some(9),
            reason: "SIGKILL".into(),
        };
        assert!(ok.is_success());
        assert!(!fail.is_success());
        assert!(fail.status_badge(false).contains("2"));
        assert!(timeout.status_badge(false).contains("timed out"));
        assert!(killed.status_badge(false).contains("killed"));
    }
}
