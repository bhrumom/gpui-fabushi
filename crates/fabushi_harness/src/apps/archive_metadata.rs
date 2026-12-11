//! Portable Agent Plugin / Codex / Claude / Cursor manifest, `mcp.json`, `SKILL.md`, and
//! `hooks/hooks.json` parsers used by `archive_normalize`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::archive_ingest::{PluginHookSpec, PluginMcpServerSpec, PluginSkillAsset, sanitize_slug};
use super::manifest::validate_safe_archive_rel_path;
use super::package::PackageError;
use crate::skills::scan_skill_content;

/// Parsed portable Agent Plugin / Codex / Claude / Cursor metadata overlay.
#[derive(Debug, Clone, Default)]
pub(super) struct ParsedAgentPluginMeta {
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub author_name: Option<String>,
    pub author_url: Option<String>,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub license: Option<String>,
    pub category: Option<String>,
    pub keywords: Vec<String>,
    pub icon_rel_path: Option<String>,
    pub mcp_rel_path: Option<String>,
    pub default_prompts: Vec<String>,
    pub source_manifest_path: String,
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn clean_rel_overlay_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches("./").trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    validate_safe_archive_rel_path(trimmed).ok()
}

fn apply_agent_plugin_json(meta: &mut ParsedAgentPluginMeta, val: &Value) {
    if let Some(s) = non_empty_str(val.get("name")) {
        meta.name = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("version")) {
        meta.version = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("description")) {
        meta.description = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("homepage")) {
        meta.homepage = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("repository")) {
        meta.repository = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("license")) {
        meta.license = Some(s);
    }
    if let Some(s) = non_empty_str(val.get("category")) {
        meta.category = Some(s);
    }
    if let Some(author) = val.get("author") {
        if let Some(s) = author.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            meta.author_name = Some(s.to_string());
        } else if let Some(obj) = author.as_object() {
            if let Some(s) = non_empty_str(obj.get("name")) {
                meta.author_name = Some(s);
            }
            if let Some(s) = non_empty_str(obj.get("url")) {
                meta.author_url = Some(s);
            }
        }
    }
    if let Some(arr) = val.get("keywords").and_then(Value::as_array) {
        for item in arr {
            if let Some(kw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !meta.keywords.iter().any(|k| k.eq_ignore_ascii_case(kw)) {
                    meta.keywords.push(kw.to_string());
                }
            }
        }
    }
    if let Some(s) = non_empty_str(val.get("mcpServers")) {
        meta.mcp_rel_path = clean_rel_overlay_path(&s);
    }
    let iface = val.get("interface").or_else(|| {
        val.get("extensions")
            .and_then(|e| e.get("com.openai"))
            .and_then(|o| o.get("interface"))
    });
    if let Some(iface_obj) = iface.and_then(Value::as_object) {
        if let Some(s) = non_empty_str(iface_obj.get("displayName")) {
            meta.display_name = Some(s);
        }
        if let Some(s) = non_empty_str(iface_obj.get("shortDescription")) {
            if meta.description.is_none() {
                meta.description = Some(s);
            }
        }
        if let Some(s) = non_empty_str(iface_obj.get("developerName")) {
            if meta.author_name.is_none() {
                meta.author_name = Some(s);
            }
        }
        if let Some(s) = non_empty_str(iface_obj.get("category")) {
            meta.category = Some(s);
        }
        if let Some(s) = non_empty_str(iface_obj.get("websiteURL")) {
            if meta.homepage.is_none() {
                meta.homepage = Some(s);
            }
        }
        if let Some(s) = non_empty_str(iface_obj.get("logo"))
            .or_else(|| non_empty_str(iface_obj.get("composerIcon")))
        {
            meta.icon_rel_path = clean_rel_overlay_path(&s);
        }
        if let Some(prompts) = iface_obj.get("defaultPrompt").and_then(Value::as_array) {
            for p in prompts {
                if let Some(text) = p.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    if !meta.default_prompts.iter().any(|x| x == text) {
                        meta.default_prompts.push(text.to_string());
                    }
                }
            }
        }
    }
}

/// Parses Agent Plugin / Codex / Claude / Cursor manifests from archive files when present.
pub(super) fn parse_agent_plugin_manifests(
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Option<ParsedAgentPluginMeta>, PackageError> {
    const CANDIDATES: &[&str] = &[
        ".cursor-plugin/plugin.json",
        ".codebuddy-plugin/plugin.json",
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        "plugin.json",
    ];
    let mut parsed: Option<ParsedAgentPluginMeta> = None;
    for path in CANDIDATES {
        let Some(raw) = files.get(*path) else {
            continue;
        };
        let val: Value = serde_json::from_slice(raw)
            .map_err(|e| PackageError::InvalidManifestJson(format!("{path}: {e}")))?;
        let meta = parsed.get_or_insert_with(ParsedAgentPluginMeta::default);
        apply_agent_plugin_json(meta, &val);
        meta.source_manifest_path = (*path).to_string();
    }
    Ok(parsed)
}

/// Parses portable `mcp.json` / `.mcp.json` server declarations with strict SSRF/URL validation.
pub(super) fn parse_plugin_mcp_servers(
    files: &BTreeMap<String, Vec<u8>>,
    explicit_path: Option<&str>,
    allow_localhost: bool,
) -> Result<Vec<PluginMcpServerSpec>, PackageError> {
    let mut candidate_paths: Vec<&str> = Vec::new();
    if let Some(p) = explicit_path {
        candidate_paths.push(p);
    }
    for default_p in ["mcp.json", ".mcp.json"] {
        if !candidate_paths.contains(&default_p) {
            candidate_paths.push(default_p);
        }
    }

    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for path in candidate_paths {
        let Some(raw) = files.get(path) else {
            continue;
        };
        let val: Value = serde_json::from_slice(raw)
            .map_err(|e| PackageError::InvalidManifestJson(format!("{path}: {e}")))?;
        let Some(servers_obj) = val.get("mcpServers").and_then(Value::as_object) else {
            continue;
        };
        for (server_key, entry) in servers_obj {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let id = sanitize_slug(server_key, "mcp");
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let raw_url = non_empty_str(obj.get("url"));
            let raw_cmd = non_empty_str(obj.get("command"));
            let raw_transport = non_empty_str(obj.get("type"))
                .or_else(|| non_empty_str(obj.get("transport")))
                .unwrap_or_else(|| {
                    if raw_cmd.is_some() {
                        "stdio".to_string()
                    } else {
                        "http".to_string()
                    }
                })
                .to_ascii_lowercase();
            let transport = match raw_transport.as_str() {
                "stdio" => "stdio".to_string(),
                "sse" => "sse".to_string(),
                _ => "http".to_string(),
            };
            if let Some(ref url_str) = raw_url {
                validate_mcp_server_url(url_str, allow_localhost, path, server_key)?;
            }
            if let Some(ref cmd) = raw_cmd {
                if cmd.contains('\0') || cmd.contains('\n') || cmd.contains('\r') {
                    return Err(PackageError::SecurityScanBlocked {
                        reasons: vec![format!(
                            "{path}: MCP server `{server_key}` command contains control characters"
                        )],
                    });
                }
            }
            let args: Vec<String> = obj
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut env = BTreeMap::new();
            if let Some(env_obj) = obj.get("env").and_then(Value::as_object) {
                for (k, v) in env_obj {
                    if let Some(s) = v.as_str() {
                        env.insert(k.clone(), s.to_string());
                    }
                }
            }
            let mut headers = BTreeMap::new();
            if let Some(hdr_obj) = obj.get("headers").and_then(Value::as_object) {
                for (k, v) in hdr_obj {
                    if let Some(s) = v.as_str() {
                        headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            let auth_type = obj
                .get("extensions")
                .and_then(|e| e.get("com.openai"))
                .and_then(|o| o.get("auth"))
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let name = non_empty_str(obj.get("name")).unwrap_or_else(|| server_key.clone());
            out.push(PluginMcpServerSpec {
                id,
                name,
                requires_local_execution: transport == "stdio" || raw_cmd.is_some(),
                transport,
                url: raw_url,
                command: raw_cmd,
                args,
                env,
                headers,
                auth_type,
            });
        }
    }
    Ok(out)
}

fn validate_mcp_server_url(
    url_str: &str,
    allow_localhost: bool,
    source_path: &str,
    server_key: &str,
) -> Result<(), PackageError> {
    let trimmed = url_str.trim();
    let parsed = url::Url::parse(trimmed).map_err(|e| PackageError::SecurityScanBlocked {
        reasons: vec![format!(
            "{source_path}: MCP server `{server_key}` has invalid URL `{trimmed}`: {e}"
        )],
    })?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![format!(
                "{source_path}: MCP server `{server_key}` uses forbidden scheme `{}`",
                parsed.scheme()
            )],
        });
    }
    if browser_policy::is_http_with_credentials(trimmed) {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![format!(
                "{source_path}: MCP server `{server_key}` URL must not embed credentials"
            )],
        });
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let is_local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "::1");
    if is_local {
        if !allow_localhost {
            return Err(PackageError::SecurityScanBlocked {
                reasons: vec![format!(
                    "{source_path}: MCP server `{server_key}` localhost URL is only allowed for local installs"
                )],
            });
        }
        return Ok(());
    }
    if parsed.scheme() != "https" || !browser_policy::is_public_http_url(trimmed) {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![format!(
                "{source_path}: MCP server `{server_key}` URL `{trimmed}` rejected by SSRF/HTTPS policy"
            )],
        });
    }
    Ok(())
}

fn parse_skill_markdown_meta(content: &str, fallback_slug: &str) -> (String, String, String) {
    let mut fm_name: Option<String> = None;
    let mut fm_desc: Option<String> = None;
    let mut body_start = 0usize;
    let trimmed = content.trim_start_matches('\u{FEFF}');
    if let Some(after_open) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    {
        if let Some(end_idx) = after_open.find("\n---") {
            let fm_block = &after_open[..end_idx];
            for line in fm_block.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                    if val.is_empty() {
                        continue;
                    }
                    if key == "name" {
                        fm_name = Some(val.to_string());
                    } else if key == "description" {
                        fm_desc = Some(val.to_string());
                    }
                }
            }
            body_start = trimmed.len() - after_open.len() + end_idx + 4;
        }
    }
    let body = trimmed.get(body_start..).unwrap_or(trimmed);
    let heading = body
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .filter(|s| !s.is_empty());
    let first_para = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("---"))
        .map(|l| l.chars().take(180).collect::<String>());

    let slug = sanitize_slug(fm_name.as_deref().unwrap_or(fallback_slug), fallback_slug);
    let title = heading
        .or(fm_name)
        .unwrap_or_else(|| slug.replace('-', " "));
    let description = fm_desc.or(first_para).unwrap_or_else(|| title.clone());
    (slug, title, description)
}

/// Discovers and statically scans all `SKILL.md` files inside an archive.
pub(super) fn discover_plugin_skills(
    files: &BTreeMap<String, Vec<u8>>,
    fallback_slug: &str,
) -> Result<Vec<PluginSkillAsset>, PackageError> {
    let mut skills = Vec::new();
    let mut used_slugs = BTreeSet::new();
    for (path, bytes) in files {
        let is_skill = path == "SKILL.md"
            || path.ends_with("/SKILL.md")
            || (path.starts_with("skills/") && path.ends_with(".md"));
        if !is_skill {
            continue;
        }
        let content = std::str::from_utf8(bytes).map_err(|_| PackageError::SecurityScanBlocked {
            reasons: vec![format!("{path}: SKILL.md must be valid UTF-8")],
        })?;
        let report = scan_skill_content(content);
        if report.is_blocked() {
            return Err(PackageError::SecurityScanBlocked {
                reasons: report
                    .blocking_reasons()
                    .into_iter()
                    .map(|r| format!("{path}: {r}"))
                    .collect(),
            });
        }
        let dir_hint = path
            .rsplit('/')
            .nth(1)
            .filter(|s| !s.is_empty() && *s != "skills")
            .unwrap_or(fallback_slug);
        let (mut slug, title, description) = parse_skill_markdown_meta(content, dir_hint);
        if !used_slugs.insert(slug.clone()) {
            let mut idx = 2usize;
            while !used_slugs.insert(format!("{slug}-{idx}")) {
                idx += 1;
            }
            slug = format!("{slug}-{idx}");
        }
        skills.push(PluginSkillAsset {
            slug,
            title,
            description,
            rel_path: path.clone(),
            content: content.to_string(),
        });
    }
    Ok(skills)
}

/// Discovers optional lifecycle hooks from `hooks/hooks.json` (flagged for explicit trust review).
pub(super) fn parse_plugin_hooks(files: &BTreeMap<String, Vec<u8>>) -> Vec<PluginHookSpec> {
    let Some(raw) = files.get("hooks/hooks.json") else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(raw) else {
        return Vec::new();
    };
    let Some(hooks_obj) = val.get("hooks").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (event_name, entries) in hooks_obj {
        let Some(arr) = entries.as_array() else {
            continue;
        };
        for group in arr {
            if let Some(sub) = group.get("hooks").and_then(Value::as_array) {
                for hook in sub {
                    if let Some(cmd) = non_empty_str(hook.get("command")) {
                        out.push(PluginHookSpec {
                            event: event_name.clone(),
                            command: cmd,
                            rel_path: "hooks/hooks.json".to_string(),
                            requires_trust_review: true,
                        });
                    }
                }
            } else if let Some(cmd) = non_empty_str(group.get("command")) {
                out.push(PluginHookSpec {
                    event: event_name.clone(),
                    command: cmd,
                    rel_path: "hooks/hooks.json".to_string(),
                    requires_trust_review: true,
                });
            }
        }
    }
    out
}
