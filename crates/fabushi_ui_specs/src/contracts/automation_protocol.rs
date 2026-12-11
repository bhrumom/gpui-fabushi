//! Pure-Rust, zero-GPUI `fabushi.automation/v1` script protocol contracts.
//!
//! Shared across Desktop Automations Studio, CLI, Server, and documentation without
//! pulling GPUI or heavy runtime dependencies into Layer 0.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Canonical protocol identifier for Fabushi zero-token automation scripts.
pub const AUTOMATION_PROTOCOL_VERSION: &str = "fabushi.automation/v1";

/// Environment variable pointing to the JSON file carrying structured script inputs.
pub const ENV_FABUSHI_INPUT: &str = "FABUSHI_INPUT";
/// Environment variable pointing to the JSON file path where a script writes structured output.
pub const ENV_FABUSHI_OUTPUT: &str = "FABUSHI_OUTPUT";
/// Environment variable pointing to the isolated cross-run JSON state file persisted in SQLite.
pub const ENV_FABUSHI_STATE_FILE: &str = "FABUSHI_STATE_FILE";
/// Isolated SQLite KV key suffix (`wf:kv:<workflow_id>:_script_state`) backing `FABUSHI_STATE_FILE`.
pub const SCRIPT_STATE_KV_KEY: &str = "_script_state";

/// Standard exit code: automation completed normally (deliver output unless `notify == false`).
pub const EXIT_CODE_SUCCESS: i32 = 0;
/// Standard exit code: clean `NO_OP` / skipped (no change detected; skip downstream delivery without error).
pub const EXIT_CODE_NO_OP: i32 = 10;
/// Standard exit code: `NEEDS_HUMAN` checkpoint (pause run as `PausedForTakeover` with reason/url).
pub const EXIT_CODE_NEEDS_HUMAN: i32 = 20;

fn default_protocol_version() -> String {
    AUTOMATION_PROTOCOL_VERSION.to_string()
}

/// Semantic outcome derived from a `fabushi.automation/v1` script's process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationExitOutcome {
    Completed,
    NoOpSkipped,
    NeedsHuman,
    Failed,
}

impl AutomationExitOutcome {
    /// Classifies an OS exit code according to `fabushi.automation/v1` semantics (`0`, `10`, `20`, other).
    pub const fn from_exit_code(code: Option<i32>) -> Self {
        match code {
            Some(EXIT_CODE_SUCCESS) => Self::Completed,
            Some(EXIT_CODE_NO_OP) => Self::NoOpSkipped,
            Some(EXIT_CODE_NEEDS_HUMAN) => Self::NeedsHuman,
            _ => Self::Failed,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NoOpSkipped => "skipped",
            Self::NeedsHuman => "needs_human",
            Self::Failed => "failed",
        }
    }

    pub const fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Completed, true) => "执行完成",
            (Self::Completed, false) => "Completed",
            (Self::NoOpSkipped, true) => "无变化跳过 (Exit 10)",
            (Self::NoOpSkipped, false) => "No-Op Skipped (Exit 10)",
            (Self::NeedsHuman, true) => "待人工接管 (Exit 20)",
            (Self::NeedsHuman, false) => "Needs Human (Exit 20)",
            (Self::Failed, true) => "执行失败",
            (Self::Failed, false) => "Failed",
        }
    }
}

/// Structured JSON payload written to `FABUSHI_INPUT` and piped to script `stdin`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationScriptInputSpec {
    #[serde(default = "default_protocol_version")]
    pub protocol: String,
    pub workflow_id: String,
    pub run_id: String,
    pub node_id: String,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    #[serde(default)]
    pub trigger_payload: Value,
    pub state_file: String,
    pub output_file: String,
    pub workdir: String,
    #[serde(default)]
    pub dry_run: bool,
}

/// Artifact reference emitted inside [`AutomationScriptOutputSpec::artifacts`].
///
/// Deserializes ergonomically from either a plain relative/absolute path string
/// (`"report.pdf"`) or a structured object (`{ "path": "report.pdf", "mime_type": "application/pdf" }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutomationArtifactSpec {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl<'de> Deserialize<'de> for AutomationArtifactSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawArtifact {
            Path(String),
            Detailed {
                path: String,
                #[serde(default)]
                mime_type: Option<String>,
                #[serde(default)]
                label: Option<String>,
            },
        }
        match RawArtifact::deserialize(deserializer)? {
            RawArtifact::Path(path) => Ok(Self {
                path,
                mime_type: None,
                label: None,
            }),
            RawArtifact::Detailed {
                path,
                mime_type,
                label,
            } => Ok(Self {
                path,
                mime_type,
                label,
            }),
        }
    }
}

/// Structured JSON output written by a script to `FABUSHI_OUTPUT` (or last stdout JSON line fallback).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AutomationScriptOutputSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<AutomationArtifactSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
}

impl AutomationScriptOutputSpec {
    /// Returns whether downstream notification/chat delivery should occur (`true` unless explicitly `Some(false)`).
    pub fn should_notify(&self) -> bool {
        self.notify.unwrap_or(true)
    }

    /// Returns the preferred human-readable display body (`markdown`, falling back to `summary`).
    pub fn display_text(&self) -> Option<&str> {
        self.markdown
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }
}

/// Pure-Rust PEP 723 inline Python script metadata (`# /// script ... # ///`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Pep723ScriptMetadataSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_python: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// Pure-Rust UI/CLI summary of permissions & verification checks recorded during dry-run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkflowDryRunPermissionSummarySpec {
    pub verified: bool,
    pub strictly_zero_token: bool,
    pub requires_desktop_local_script: bool,
    pub requires_workspace_write: bool,
    pub requires_browser: bool,
    pub requires_computer_use: bool,
    pub requires_wasm_plugin: bool,
    pub requires_ai_step: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pep723_dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_plugin_automation_id: Option<String>,
    #[serde(default)]
    pub has_plugin_ui: bool,
    pub protocol_contract_valid: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_notes: Vec<String>,
}

/// Parses a PEP 723 inline metadata block (`# /// script` ... `# ///`) from Python script source.
///
/// Returns `Ok(None)` when no block is present, `Ok(Some(meta))` when valid, or `Err(msg)` when
/// an opening `# /// script` fence is unclosed or contains malformed TOML entries.
pub fn parse_pep723_inline_metadata(
    source: &str,
) -> Result<Option<Pep723ScriptMetadataSpec>, String> {
    let mut in_block = false;
    let mut found_block = false;
    let mut toml_lines: Vec<String> = Vec::new();

    for raw_line in source.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !in_block {
            if line.trim_end() == "# /// script" {
                if found_block {
                    return Err(
                        "multiple PEP 723 `# /// script` metadata blocks are forbidden".to_string(),
                    );
                }
                in_block = true;
                found_block = true;
            }
            continue;
        }
        if line.trim_end() == "# ///" {
            in_block = false;
            break;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            toml_lines.push(rest.to_string());
        } else if line == "#" {
            toml_lines.push(String::new());
        } else {
            return Err(format!(
                "invalid PEP 723 line inside `# /// script` block (must start with `# ` or `#`): `{line}`"
            ));
        }
    }

    if in_block {
        return Err("unclosed PEP 723 `# /// script` block (missing `# ///`)".to_string());
    }
    if !found_block {
        return Ok(None);
    }

    let body = toml_lines.join("\n");
    parse_pep723_toml_body(&body).map(Some)
}

fn parse_pep723_toml_body(body: &str) -> Result<Pep723ScriptMetadataSpec, String> {
    let mut meta = Pep723ScriptMetadataSpec::default();
    let lines: Vec<&str> = body.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let trimmed = strip_toml_inline_comment(lines[idx]).trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('[') {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(format!("invalid PEP 723 assignment `{trimmed}`"));
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        match key {
            "requires-python" => {
                let parsed = parse_toml_string(val).ok_or_else(|| {
                    format!("invalid PEP 723 `requires-python` string literal: `{val}`")
                })?;
                meta.requires_python = Some(parsed);
            }
            "dependencies" => {
                let mut acc = val.to_string();
                while !array_brackets_balanced(&acc) && idx < lines.len() {
                    let next = strip_toml_inline_comment(lines[idx]).trim();
                    idx += 1;
                    if !next.is_empty() {
                        acc.push(' ');
                        acc.push_str(next);
                    }
                }
                if !array_brackets_balanced(&acc) {
                    return Err("unclosed PEP 723 `dependencies` array".to_string());
                }
                meta.dependencies = parse_toml_string_array(&acc)?;
            }
            _ => {
                // Skip unknown top-level keys (including multiline arrays) safely per PEP 723.
                let mut acc = val.to_string();
                if acc.starts_with('[') {
                    while !array_brackets_balanced(&acc) && idx < lines.len() {
                        let next = strip_toml_inline_comment(lines[idx]).trim();
                        idx += 1;
                        if !next.is_empty() {
                            acc.push(' ');
                            acc.push_str(next);
                        }
                    }
                }
            }
        }
    }

    Ok(meta)
}

fn strip_toml_inline_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_double && !in_single {
            return &line[..i];
        }
    }
    line
}

fn array_brackets_balanced(raw: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut saw_open = false;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if !in_double && !in_single {
            if ch == '[' {
                saw_open = true;
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
            }
        }
    }
    saw_open && depth == 0 && !in_double && !in_single
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next()? {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Some(s[1..s.len() - 1].to_string());
    }
    None
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
    let s = raw.trim();
    let inner = s
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(|| format!("PEP 723 `dependencies` must be a TOML string array, got `{s}`"))?;
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            current.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
        } else if ch == ',' && !in_double && !in_single {
            let token = current.trim();
            if !token.is_empty() {
                let parsed = parse_toml_string(token).ok_or_else(|| {
                    format!("invalid string item `{token}` in PEP 723 `dependencies`")
                })?;
                items.push(parsed);
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        let parsed = parse_toml_string(tail)
            .ok_or_else(|| format!("invalid string item `{tail}` in PEP 723 `dependencies`"))?;
        items.push(parsed);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_classification_matches_automation_v1_contract() {
        assert_eq!(
            AutomationExitOutcome::from_exit_code(Some(0)),
            AutomationExitOutcome::Completed
        );
        assert_eq!(
            AutomationExitOutcome::from_exit_code(Some(10)),
            AutomationExitOutcome::NoOpSkipped
        );
        assert_eq!(
            AutomationExitOutcome::from_exit_code(Some(20)),
            AutomationExitOutcome::NeedsHuman
        );
        assert_eq!(
            AutomationExitOutcome::from_exit_code(Some(1)),
            AutomationExitOutcome::Failed
        );
        assert_eq!(
            AutomationExitOutcome::from_exit_code(None),
            AutomationExitOutcome::Failed
        );
    }

    #[test]
    fn pep723_parser_extracts_single_and_multiline_metadata() {
        let script = r#"#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "requests>=2.32.0", # HTTP client
#   'beautifulsoup4>=4.12',
# ]
# ///
print("hello")
"#;
        let meta = parse_pep723_inline_metadata(script)
            .expect("parse valid PEP 723")
            .expect("metadata present");
        assert_eq!(meta.requires_python.as_deref(), Some(">=3.11"));
        assert_eq!(
            meta.dependencies,
            vec!["requests>=2.32.0".to_string(), "beautifulsoup4>=4.12".to_string()]
        );

        assert_eq!(
            parse_pep723_inline_metadata("print('plain')\n").unwrap(),
            None
        );
        assert!(parse_pep723_inline_metadata("# /// script\n# requires-python = \">=3.11\"\n").is_err());
    }

    #[test]
    fn output_spec_accepts_both_string_and_detailed_artifacts() {
        let raw = r#"{
            "status": "ok",
            "summary": "Found 2 items",
            "artifacts": [
                "report.pdf",
                { "path": "shot.png", "mime_type": "image/png", "label": "Capture" }
            ],
            "notify": false
        }"#;
        let parsed: AutomationScriptOutputSpec = serde_json::from_str(raw).expect("parse output");
        assert!(!parsed.should_notify());
        assert_eq!(parsed.artifacts.len(), 2);
        assert_eq!(parsed.artifacts[0].path, "report.pdf");
        assert_eq!(parsed.artifacts[1].mime_type.as_deref(), Some("image/png"));
        assert_eq!(parsed.display_text(), Some("Found 2 items"));
    }
}
