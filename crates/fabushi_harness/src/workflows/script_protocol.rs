//! Zero-Token Automation Script Execution Protocol (`fabushi.automation/v1`).
//!
//! Provides:
//! - Structured `FABUSHI_INPUT` JSON file (also piped to child `stdin`)
//! - Structured `FABUSHI_OUTPUT` JSON file with stdout last-line JSON fallback (`stderr` strictly logs)
//! - Cross-run `FABUSHI_STATE_FILE` seeded from `WorkflowStateStore` (`wf:kv:<workflow_id>:_script_state`)
//!   and atomically persisted back to SQLite when modified (unless `dry_run`)
//! - Standard exit code classification (`0` Completed, `10` NO_OP Skipped, `20` NEEDS_HUMAN Takeover)

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::atomic_io::write_file_atomic;
use crate::workflows::durable::WorkflowStateStore;
use crate::workflows::expr::redact_secrets_in_value;

/// Canonical protocol version for Fabushi zero-token automation scripts.
pub const AUTOMATION_PROTOCOL_VERSION: &str = "fabushi.automation/v1";

/// Env var pointing to the JSON input envelope file (also piped to `stdin`).
pub const ENV_FABUSHI_INPUT: &str = "FABUSHI_INPUT";
/// Env var pointing to the JSON output file written by the script.
pub const ENV_FABUSHI_OUTPUT: &str = "FABUSHI_OUTPUT";
/// Env var pointing to the cross-run persistent JSON state file.
pub const ENV_FABUSHI_STATE_FILE: &str = "FABUSHI_STATE_FILE";
/// Isolated KV key inside `WorkflowStateStore` (`wf:kv:<workflow_id>:_script_state`).
pub const SCRIPT_STATE_KV_KEY: &str = "_script_state";

/// Standard exit code: completed normally (delivers output unless `notify == false`).
pub const EXIT_CODE_SUCCESS: i32 = 0;
/// Standard exit code: clean `NO_OP` / skipped (no change; suppresses downstream delivery cleanly).
pub const EXIT_CODE_NO_OP: i32 = 10;
/// Standard exit code: `NEEDS_HUMAN` (pauses run as `PausedForTakeover` with checkpoint reason/url).
pub const EXIT_CODE_NEEDS_HUMAN: i32 = 20;

const MAX_OUTPUT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_STATE_FILE_BYTES: u64 = 2 * 1024 * 1024;

fn default_protocol_version() -> String {
    AUTOMATION_PROTOCOL_VERSION.to_string()
}

/// Semantic outcome derived from a `fabushi.automation/v1` script exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationExitCode {
    Completed,
    NoOpSkipped,
    NeedsHuman,
    Failed(Option<i32>),
}

impl AutomationExitCode {
    pub const fn classify(code: Option<i32>) -> Self {
        match code {
            Some(EXIT_CODE_SUCCESS) => Self::Completed,
            Some(EXIT_CODE_NO_OP) => Self::NoOpSkipped,
            Some(EXIT_CODE_NEEDS_HUMAN) => Self::NeedsHuman,
            other => Self::Failed(other),
        }
    }
}

/// Structured input envelope serialized to `FABUSHI_INPUT` and passed on `stdin`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationScriptInput {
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

/// Artifact emitted by an automation script (supports string path or structured object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutomationArtifact {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl<'de> Deserialize<'de> for AutomationArtifact {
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

/// Structured output contract written by a script to `FABUSHI_OUTPUT` or last stdout JSON line.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AutomationScriptOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<AutomationArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
}

impl AutomationScriptOutput {
    /// Returns `true` unless the script explicitly set `"notify": false`.
    pub fn should_notify(&self) -> bool {
        self.notify.unwrap_or(true)
    }

    /// Returns the first screenshot/image artifact path if any was attached.
    pub fn first_image_artifact_path(&self) -> Option<String> {
        self.artifacts
            .iter()
            .find(|a| {
                a.mime_type
                    .as_deref()
                    .is_some_and(|m| m.starts_with("image/"))
                    || a.path.ends_with(".png")
                    || a.path.ends_with(".jpg")
                    || a.path.ends_with(".jpeg")
                    || a.path.ends_with(".webp")
            })
            .map(|a| a.path.clone())
    }
}

/// Isolated per-execution protocol I/O directory managing `FABUSHI_INPUT`, `FABUSHI_OUTPUT`,
/// and SQLite-backed `FABUSHI_STATE_FILE` with RAII cleanup.
pub(crate) struct ScriptIoSession {
    _dir: TempDir,
    io_dir_path: PathBuf,
    input_path: PathBuf,
    output_path: PathBuf,
    state_path: PathBuf,
    initial_state_bytes: Vec<u8>,
}

impl ScriptIoSession {
    /// Creates an owner-only (`0700`) temp directory, writes `FABUSHI_INPUT` (`0600`),
    /// and seeds `FABUSHI_STATE_FILE` (`0600`) from `wf:kv:<workflow_id>:_script_state`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        store: &WorkflowStateStore,
        workflow_id: &str,
        run_id: &str,
        node_id: &str,
        trigger_payload: &Value,
        workdir: &Path,
        dry_run: bool,
    ) -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("fabushi-script-io-")
            .tempdir()
            .map_err(|e| format!("failed creating script I/O directory: {e}"))?;
        let io_dir_path = dir.path().to_path_buf();
        harden_io_dir_0700(&io_dir_path);

        let input_path = io_dir_path.join("input.json");
        let output_path = io_dir_path.join("output.json");
        let state_path = io_dir_path.join("state.json");

        let seeded_state = store
            .kv_get(workflow_id, SCRIPT_STATE_KV_KEY)
            .map_err(|e| format!("failed reading workflow script state from SQLite: {e}"))?
            .unwrap_or_else(|| json!({}));
        let initial_state_bytes = serde_json::to_vec_pretty(&seeded_state)
            .map_err(|e| format!("failed serializing seeded script state: {e}"))?;
        write_file_atomic(&state_path, &initial_state_bytes, true)
            .map_err(|e| format!("failed seeding FABUSHI_STATE_FILE: {e}"))?;

        let params = extract_params_map(trigger_payload);
        let envelope = AutomationScriptInput {
            protocol: AUTOMATION_PROTOCOL_VERSION.to_string(),
            workflow_id: workflow_id.to_string(),
            run_id: run_id.to_string(),
            node_id: node_id.to_string(),
            params,
            trigger_payload: trigger_payload.clone(),
            state_file: state_path.to_string_lossy().to_string(),
            output_file: output_path.to_string_lossy().to_string(),
            workdir: workdir.to_string_lossy().to_string(),
            dry_run,
        };
        let input_bytes = serde_json::to_vec_pretty(&envelope)
            .map_err(|e| format!("failed serializing FABUSHI_INPUT envelope: {e}"))?;
        write_file_atomic(&input_path, &input_bytes, true)
            .map_err(|e| format!("failed writing FABUSHI_INPUT: {e}"))?;

        Ok(Self {
            _dir: dir,
            io_dir_path,
            input_path,
            output_path,
            state_path,
            initial_state_bytes,
        })
    }

    pub(crate) fn io_dir(&self) -> &Path {
        &self.io_dir_path
    }

    pub(crate) fn input_path(&self) -> &Path {
        &self.input_path
    }

    pub(crate) fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            (
                ENV_FABUSHI_INPUT.to_string(),
                self.input_path.to_string_lossy().to_string(),
            ),
            (
                ENV_FABUSHI_OUTPUT.to_string(),
                self.output_path.to_string_lossy().to_string(),
            ),
            (
                ENV_FABUSHI_STATE_FILE.to_string(),
                self.state_path.to_string_lossy().to_string(),
            ),
        ]
    }

    /// Reads `FABUSHI_OUTPUT` if non-empty, otherwise attempts stdout last-line JSON fallback.
    /// `stderr` is strictly reserved for logs and NEVER parsed as structured output.
    pub(crate) fn read_structured_output(
        &self,
        stdout: &str,
    ) -> Result<(Option<AutomationScriptOutput>, &'static str), String> {
        if self.output_path.is_file() {
            let raw = read_file_bounded(&self.output_path, MAX_OUTPUT_FILE_BYTES)
                .map_err(|e| format!("failed reading FABUSHI_OUTPUT: {e}"))?;
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let parsed: AutomationScriptOutput = serde_json::from_str(trimmed)
                    .map_err(|e| format!("FABUSHI_OUTPUT contains invalid JSON: {e}"))?;
                return Ok((Some(parsed), "fabushi_output_file"));
            }
        }
        if let Some(parsed) = parse_stdout_last_line_json(stdout) {
            return Ok((Some(parsed), "stdout_last_line_json"));
        }
        Ok((None, "plain_stdout"))
    }

    /// Persists `FABUSHI_STATE_FILE` back to `wf:kv:<workflow_id>:_script_state` if modified.
    /// Returns `Ok(true)` when state changed (and was persisted if `!dry_run`).
    pub(crate) fn commit_state_if_modified(
        &self,
        store: &WorkflowStateStore,
        workflow_id: &str,
        dry_run: bool,
        touched_secrets: &[String],
    ) -> Result<bool, String> {
        if !self.state_path.is_file() {
            return Ok(false);
        }
        let raw_bytes = read_bytes_bounded(&self.state_path, MAX_STATE_FILE_BYTES)
            .map_err(|e| format!("failed reading FABUSHI_STATE_FILE: {e}"))?;
        if raw_bytes == self.initial_state_bytes {
            return Ok(false);
        }
        let text = String::from_utf8(raw_bytes)
            .map_err(|e| format!("FABUSHI_STATE_FILE is not valid UTF-8: {e}"))?;
        let trimmed = text.trim();
        let parsed: Value = if trimmed.is_empty() {
            json!({})
        } else {
            serde_json::from_str(trimmed)
                .map_err(|e| format!("FABUSHI_STATE_FILE contains invalid JSON: {e}"))?
        };
        let safe_state = redact_secrets_in_value(&parsed, touched_secrets);
        if !dry_run {
            store
                .kv_set(workflow_id, SCRIPT_STATE_KV_KEY, &safe_state)
                .map_err(|e| format!("failed persisting FABUSHI_STATE_FILE to SQLite: {e}"))?;
        }
        Ok(true)
    }
}

/// Attempts to parse the last non-empty line of `stdout` as a JSON object matching
/// [`AutomationScriptOutput`]. Never parses `stderr`.
pub fn parse_stdout_last_line_json(stdout: &str) -> Option<AutomationScriptOutput> {
    let last_line = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if !last_line.starts_with('{') || !last_line.ends_with('}') {
        return None;
    }
    let val: Value = serde_json::from_str(last_line).ok()?;
    let obj = val.as_object()?;
    const KNOWN_KEYS: &[&str] = &[
        "status",
        "summary",
        "markdown",
        "data",
        "artifacts",
        "checkpoint_reason",
        "checkpoint_url",
        "notify",
    ];
    if !obj.keys().any(|k| KNOWN_KEYS.contains(&k.as_str())) {
        return None;
    }
    serde_json::from_value(val).ok()
}

fn extract_params_map(trigger_payload: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    if let Some(params_obj) = trigger_payload.get("params").and_then(Value::as_object) {
        for (k, v) in params_obj {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn read_bytes_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!("file exceeds maximum size limit ({max_bytes} bytes)"));
    }
    Ok(buf)
}

fn read_file_bounded(path: &Path, max_bytes: u64) -> Result<String, String> {
    let bytes = read_bytes_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"))
}

fn harden_io_dir_0700(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}
