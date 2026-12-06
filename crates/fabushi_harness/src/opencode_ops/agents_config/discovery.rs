//! Dynamic `.opencode`/`.fabushi` markdown discovery, live `AGENTS.md`/`CLAUDE.md`
//! instruction tracking, and layered JSONC configuration loading (`OC-F22`).

use super::*;
use crate::opencode_ops::sha256_hex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredExtensions {
    pub agents: Vec<AgentDefinition>,
    pub commands: Vec<DiscoveredCommand>,
}

pub fn discover_custom_agents_and_commands(
    search_roots: &[&Path],
    plan_dir: &Path,
) -> Result<DiscoveredExtensions, ConfigError> {
    let mut agents_by_id = BTreeMap::new();
    let mut cmds_by_name = BTreeMap::new();
    for root in search_roots {
        for namespace in [".opencode", ".fabushi"] {
            let ns_dir = root.join(namespace);
            let agents_dir = ns_dir.join("agents");
            if agents_dir.is_dir() {
                for md_path in sorted_markdown_files(&agents_dir)? {
                    let agent =
                        parse_agent_markdown(&md_path, &read_utf8_file(&md_path)?, plan_dir)?;
                    agents_by_id.insert(agent.id.clone(), agent);
                }
            }
            let commands_dir = ns_dir.join("commands");
            if commands_dir.is_dir() {
                for md_path in sorted_markdown_files(&commands_dir)? {
                    let cmd =
                        parse_command_markdown(&md_path, namespace, &read_utf8_file(&md_path)?)?;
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
    let io_err = |e: std::io::Error| ConfigError::IoError {
        path: dir.display().to_string(),
        message: e.to_string(),
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io_err)? {
        let path = entry.map_err(io_err)?.path();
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

fn meta_non_empty(meta: &BTreeMap<String, String>, key: &str) -> Option<String> {
    meta.get(key).filter(|s| !s.is_empty()).cloned()
}

fn split_frontmatter(raw: &str) -> (BTreeMap<String, String>, String) {
    let trimmed_bom = raw.trim_start_matches('\u{feff}');
    let mut lines = trimmed_bom.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (BTreeMap::new(), trimmed_bom.trim().to_string());
    }
    let (mut meta, mut body_lines, mut in_fm) = (BTreeMap::new(), Vec::new(), true);
    for line in lines {
        if in_fm {
            if line.trim() == "---" {
                in_fm = false;
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    meta.insert(
                        key,
                        v.trim().trim_matches(|c| c == '"' || c == '\'').to_string(),
                    );
                }
            }
        } else {
            body_lines.push(line);
        }
    }
    if in_fm {
        (BTreeMap::new(), trimmed_bom.trim().to_string())
    } else {
        (meta, body_lines.join("\n").trim().to_string())
    }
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
    let name = meta_non_empty(&meta, "name").unwrap_or(stem);
    let mode = match meta_non_empty(&meta, "mode") {
        Some(m) => AgentMode::parse(&m)?,
        None => AgentMode::Build,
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
    let permissions = match mode {
        AgentMode::Plan => plan_mode_rules(plan_dir),
        AgentMode::Explore => explore_mode_rules(),
        AgentMode::Build => vec![PermissionRule::ask("read", "*.env*")],
    };
    Ok(AgentDefinition {
        id: name.to_ascii_lowercase(),
        description: meta_non_empty(&meta, "description")
            .unwrap_or_else(|| format!("Custom agent '{name}' loaded from {}", path.display())),
        name,
        kind,
        mode,
        model: meta_non_empty(&meta, "model"),
        temperature: meta.get("temperature").and_then(|s| s.parse::<f32>().ok()),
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
    let name = meta_non_empty(&meta, "name").unwrap_or(stem);
    Ok(DiscoveredCommand {
        description: meta_non_empty(&meta, "description")
            .unwrap_or_else(|| format!("Custom command '/{name}'")),
        name,
        template: body,
        agent: meta_non_empty(&meta, "agent"),
        model: meta_non_empty(&meta, "model"),
        source_namespace: namespace.to_string(),
        source_path: path.to_path_buf(),
    })
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredInstructionFile {
    pub file_name: String,
    pub path: PathBuf,
    pub content: String,
    pub sha256: String,
    pub distance_from_cwd: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNotice {
    pub kind: NoticeKind,
    pub summary: String,
    pub changed_paths: Vec<PathBuf>,
    pub files: Vec<DiscoveredInstructionFile>,
}

fn read_instruction_entry(
    path: &Path,
    file_name: &str,
    distance: usize,
    seen: &mut BTreeSet<PathBuf>,
) -> Option<DiscoveredInstructionFile> {
    if !path.is_file() {
        return None;
    }
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(canon.clone()) {
        return None;
    }
    let content = std::fs::read_to_string(&canon).ok()?;
    Some(DiscoveredInstructionFile {
        file_name: file_name.to_string(),
        path: canon,
        sha256: sha256_hex(content.as_bytes()),
        content,
        distance_from_cwd: distance,
    })
}

pub fn discover_instruction_files(
    start_dir: &Path,
    stop_at: Option<&Path>,
    global_claude_md: Option<&Path>,
) -> Vec<DiscoveredInstructionFile> {
    let canon_start = std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    let canon_stop = stop_at.map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let (mut layers, mut seen) = (Vec::new(), BTreeSet::new());
    let (mut cursor, mut distance) = (Some(canon_start.as_path()), 0usize);

    while let Some(dir) = cursor {
        if distance > 64 {
            break;
        }
        let layer: Vec<_> = ["AGENTS.md", "CLAUDE.md"]
            .into_iter()
            .filter_map(|fname| read_instruction_entry(&dir.join(fname), fname, distance, &mut seen))
            .collect();
        if !layer.is_empty() {
            layers.push(layer);
        }
        if canon_stop.as_deref() == Some(dir) {
            break;
        }
        cursor = dir.parent();
        distance += 1;
    }

    layers.reverse();
    let mut out: Vec<_> = global_claude_md
        .and_then(|p| read_instruction_entry(p, "CLAUDE.md", usize::MAX, &mut seen))
        .into_iter()
        .collect();
    out.extend(layers.into_iter().flatten());
    out
}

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
        let names: Vec<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
        Some(AgentNotice {
            kind: NoticeKind::Instructions,
            summary: format!("Loaded workspace instructions: {}", names.join(", ")),
            changed_paths: changed,
            files,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLayerKind {
    Project,
    Global,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigLayer {
    pub kind: ConfigLayerKind,
    pub path: PathBuf,
    pub value: Value,
}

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

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas before `}`/`]`.
pub fn strip_jsonc(input: &str, path_label: &str) -> Result<String, ConfigError> {
    let chars: Vec<char> = input.chars().collect();
    let mut no_comments = String::with_capacity(input.len());
    let (mut i, mut line, mut in_str, mut esc) = (0usize, 1usize, false, false);

    while i < chars.len() {
        let ch = chars[i];
        if in_str {
            no_comments.push(ch);
            if ch == '\n' {
                line += 1;
            }
            esc = if esc { false } else { ch == '\\' };
            if !esc && ch == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_str = true;
            no_comments.push(ch);
            i += 1;
        } else if ch == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && chars.get(i + 1) == Some(&'*') {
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
        } else {
            if ch == '\n' {
                line += 1;
            }
            no_comments.push(ch);
            i += 1;
        }
    }

    let c2: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let (mut j, mut in_str2, mut esc2) = (0usize, false, false);
    while j < c2.len() {
        let ch = c2[j];
        if in_str2 {
            out.push(ch);
            esc2 = if esc2 { false } else { ch == '\\' };
            if !esc2 && ch == '"' {
                in_str2 = false;
            }
            j += 1;
            continue;
        }
        if ch == '"' {
            in_str2 = true;
        } else if ch == ','
            && matches!(c2[j + 1..].iter().find(|c| !c.is_whitespace()), Some('}' | ']'))
        {
            j += 1;
            continue;
        }
        out.push(ch);
        j += 1;
    }
    Ok(out)
}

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

pub struct LayeredConfigLoader;

impl LayeredConfigLoader {
    pub fn load_from_dirs(
        system_dir: Option<&Path>,
        global_dir: Option<&Path>,
        project_dir: Option<&Path>,
    ) -> Result<OpenCodeConfig, ConfigError> {
        let mut layers = Vec::new();
        for (dir_opt, kind) in [
            (project_dir, ConfigLayerKind::Project),
            (global_dir, ConfigLayerKind::Global),
            (system_dir, ConfigLayerKind::System),
        ] {
            if let Some(dir) = dir_opt {
                for rel in [
                    "opencode.json",
                    "opencode.jsonc",
                    ".opencode/opencode.json",
                    ".opencode/opencode.jsonc",
                ] {
                    let cand = dir.join(rel);
                    if cand.is_file() {
                        let value = parse_opencode_jsonc(
                            &read_utf8_file(&cand)?,
                            &cand.display().to_string(),
                        )?;
                        layers.push(ConfigLayer {
                            kind,
                            path: cand,
                            value,
                        });
                    }
                }
            }
        }
        Self::merge_layers(&layers)
    }

    pub fn merge_layers(layers: &[ConfigLayer]) -> Result<OpenCodeConfig, ConfigError> {
        let mut ordered: Vec<&ConfigLayer> = layers.iter().collect();
        ordered.sort_by_key(|layer| layer.kind);
        let (mut merged, mut layers_loaded, mut merged_permissions) =
            (Value::Object(Map::new()), Vec::new(), Vec::new());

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
        let get_str = |k: &str| merged.get(k).and_then(Value::as_str).map(ToString::to_string);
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
            default_agent: get_str("default_agent").or_else(|| get_str("agent")),
            mode: get_str("mode"),
            model: get_str("model"),
            theme: get_str("theme"),
            auto_accept: merged.get("auto_accept").and_then(Value::as_bool),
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
        (dst, src) => *dst = src.clone(),
    }
}
