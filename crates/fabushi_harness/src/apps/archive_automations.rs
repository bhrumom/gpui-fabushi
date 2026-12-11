//! First-class automation discovery, schema parsing, safety validation, and platform-boundary
//! enforcement for standard `.zip` / `.tar.gz` / `.tar` / `.fapp` plugin archives
//! (`fabushi_harness::apps::archive_automations`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::archive_ingest::sanitize_slug;
pub use super::archive_script_scan::{
    PluginScriptAsset, PluginScriptSafetyIssue, discover_plugin_scripts, infer_script_interpreter,
    is_bundled_script_path, parse_pep723_metadata, scan_script_content_safety,
};
use super::archive_script_scan::{detect_hardcoded_secret_leak, is_safe_secret_placeholder};
use super::manifest::{AppPlatform, FabushiAppManifestV1, validate_safe_archive_rel_path};
use super::package::PackageError;
use super::web_inspect::contains_bidi_or_invisible_control;
use crate::scheduler::{MisfirePolicy, ScheduleSpec, validate_schedule_spec};
use crate::workflows::{
    DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode, detect_external_scheduler_command,
    validate_workflow,
};

/// Canonical schema identifier for plugin `automations.json` files.
pub const FABUSHI_AUTOMATIONS_SCHEMA_V1: &str = "fabushi.automations/v1";

/// Standard root automation manifest filename inside a plugin archive.
pub const AUTOMATIONS_MANIFEST_PATH: &str = "automations.json";

/// Execution runtime category classified for a discovered plugin automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginAutomationRuntime {
    /// Desktop-native local script (`scripts/*.py`, `scripts/*.sh`, `RunOp::ShellScript`).
    Script,
    /// Desktop-native browser automation (`RunOp::BrowserScript`).
    BrowserScript,
    /// Desktop-native CUA / software automation (`RunOp::ComputerScript`).
    ComputerScript,
    /// Cross-platform sandboxed `logic/plugin.wasm` scheduled automation.
    Wasm,
    /// Cross-platform pure HTTP / KV / ToolCall / Transform workflow.
    Workflow,
    /// Workflow containing at least one `FlowNodeKind::AiStep`.
    HybridAi,
}

impl PluginAutomationRuntime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::BrowserScript => "browser_script",
            Self::ComputerScript => "computer_script",
            Self::Wasm => "wasm",
            Self::Workflow => "workflow",
            Self::HybridAi => "hybrid_ai",
        }
    }

    /// Returns `true` when this automation requires local desktop execution (`python`/`sh`/`browser`/`cua`).
    pub fn requires_desktop(self) -> bool {
        matches!(self, Self::Script | Self::BrowserScript | Self::ComputerScript)
    }

    /// Returns `true` when this automation runs deterministically with 0 LLM tokens.
    pub fn is_zero_token(self) -> bool {
        !matches!(self, Self::HybridAi)
    }
}

fn default_true() -> bool {
    true
}

fn default_zero_token_mode() -> WorkflowExecutionMode {
    WorkflowExecutionMode::ZeroTokenScript
}

/// Declarative automation definition carried inside `automations.json`, `automations/*.json`,
/// or synthesized from `workflows/*.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAutomationSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_zero_token_mode")]
    pub mode: WorkflowExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default, alias = "misfire_policy")]
    pub misfire_policy: MisfirePolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, alias = "deliver_to_chat")]
    pub deliver_to_chat: bool,
    #[serde(default, alias = "script_path", skip_serializing_if = "Option::is_none")]
    pub script_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, alias = "timeout_secs", skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, alias = "wasm_scheduled")]
    pub wasm_scheduled: bool,
    #[serde(default, alias = "default_params", skip_serializing_if = "Value::is_null")]
    pub default_params: Value,
    #[serde(default, alias = "required_secrets", skip_serializing_if = "Vec::is_empty")]
    pub required_secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<DurableWorkflow>,
}

/// Verified & classified automation asset discovered inside a plugin archive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAutomationAsset {
    pub spec: PluginAutomationSpec,
    pub source_rel_path: String,
    pub runtime: PluginAutomationRuntime,
    pub requires_desktop: bool,
    pub is_zero_token: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub referenced_scripts: Vec<String>,
}

/// Validates a single [`PluginAutomationSpec`] against archive files, schedules, and static safety rules.
pub fn scan_automation_spec_safety(
    source_path: &str,
    spec: &PluginAutomationSpec,
    files: &BTreeMap<String, Vec<u8>>,
) -> Vec<PluginScriptSafetyIssue> {
    let mut issues = Vec::new();
    if spec.id.trim().is_empty()
        || spec.id.contains("..")
        || spec.id.contains('/')
        || spec.id.contains('\\')
        || !spec
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "automation.invalid_id".to_string(),
            path: source_path.to_string(),
            message: format!("invalid automation id `{}`", spec.id),
            fix_hint: "Use [a-zA-Z0-9._-] only without path traversal.".to_string(),
        });
    }

    if let Some(ref sched) = spec.schedule {
        if let Err(err) = validate_schedule_spec(sched) {
            issues.push(PluginScriptSafetyIssue {
                rule_id: "automation.invalid_schedule".to_string(),
                path: source_path.to_string(),
                message: format!("automation `{}` has invalid schedule: {err}", spec.id),
                fix_hint: "Use valid 5-field cron, macro, interval, and IANA timezone.".to_string(),
            });
        }
    }

    if let Some(ref script_rel) = spec.script_path {
        match validate_safe_archive_rel_path(script_rel.trim_start_matches("./")) {
            Ok(clean) => {
                if !files.contains_key(&clean) {
                    issues.push(PluginScriptSafetyIssue {
                        rule_id: "automation.missing_script".to_string(),
                        path: source_path.to_string(),
                        message: format!(
                            "automation `{}` references missing bundled script `{clean}`",
                            spec.id
                        ),
                        fix_hint: format!("Include `{clean}` inside the archive."),
                    });
                }
            }
            Err(reason) => {
                issues.push(PluginScriptSafetyIssue {
                    rule_id: "automation.path_traversal".to_string(),
                    path: source_path.to_string(),
                    message: format!("unsafe scriptPath `{script_rel}`: {reason}"),
                    fix_hint: "Use a safe archive-relative path like `scripts/run.py`.".to_string(),
                });
            }
        }
    }

    if spec.wasm_scheduled && !files.keys().any(|p| p.ends_with(".wasm")) {
        issues.push(PluginScriptSafetyIssue {
            rule_id: "automation.missing_wasm".to_string(),
            path: source_path.to_string(),
            message: format!(
                "automation `{}` sets wasmScheduled=true but archive contains no `.wasm` module",
                spec.id
            ),
            fix_hint: "Bundle `logic/plugin.wasm` inside the archive.".to_string(),
        });
    }

    for arg in &spec.args {
        issues.extend(scan_script_content_safety(source_path, arg));
    }
    for (k, v) in &spec.env {
        let lower_k = k.to_ascii_lowercase();
        let lower_v = v.to_ascii_lowercase();
        if let Some(sched_lbl) = detect_external_scheduler_command(v) {
            issues.push(PluginScriptSafetyIssue {
                rule_id: "script.external_os_scheduler".to_string(),
                path: source_path.to_string(),
                message: format!("env `{k}` references forbidden OS scheduler ({sched_lbl})"),
                fix_hint: "Remove external OS scheduler commands from env.".to_string(),
            });
        }
        let is_secret_key = ["key", "secret", "token", "password", "passwd"]
            .iter()
            .any(|needle| lower_k.contains(needle));
        if (is_secret_key && v.len() >= 12 && !is_safe_secret_placeholder(v))
            || detect_hardcoded_secret_leak(v, &lower_v).is_some()
        {
            issues.push(PluginScriptSafetyIssue {
                rule_id: "script.hardcoded_credential".to_string(),
                path: source_path.to_string(),
                message: format!("env `{k}` appears to contain a hardcoded credential"),
                fix_hint:
                    "Use `{{vault:SECRET_NAME}}` instead of literal secrets in `automations.json`."
                        .to_string(),
            });
        }
    }

    if let Some(ref wf) = spec.workflow {
        let report = validate_workflow(wf, spec.mode, spec.schedule.as_ref());
        if !report.valid {
            for issue in report.issues {
                issues.push(PluginScriptSafetyIssue {
                    rule_id: format!("workflow.{}", issue.code),
                    path: source_path.to_string(),
                    message: format!("{}: {}", issue.field, issue.message),
                    fix_hint: issue
                        .hint
                        .unwrap_or_else(|| "Fix workflow definition in archive.".to_string()),
                });
            }
        }
        scan_workflow_inline_scripts(source_path, wf, &mut issues);
    }

    issues
}

fn scan_workflow_inline_scripts(
    source_path: &str,
    wf: &DurableWorkflow,
    issues: &mut Vec<PluginScriptSafetyIssue>,
) {
    for node in &wf.nodes {
        if let FlowNodeKind::Run { ops, .. } = &node.kind {
            scan_ops_safety(source_path, ops, issues);
        }
    }
}

fn scan_ops_safety(
    source_path: &str,
    ops: &[RunOp],
    issues: &mut Vec<PluginScriptSafetyIssue>,
) {
    for op in ops {
        match op {
            RunOp::ShellScript {
                program,
                args,
                inline_script,
                cwd,
                env,
                ..
            } => {
                issues.extend(scan_script_content_safety(source_path, program));
                for arg in args {
                    issues.extend(scan_script_content_safety(source_path, arg));
                }
                if let Some(code) = inline_script {
                    issues.extend(scan_script_content_safety(source_path, code));
                }
                if let Some(dir) = cwd {
                    if dir.contains("..") {
                        issues.push(PluginScriptSafetyIssue {
                            rule_id: "script.path_traversal".to_string(),
                            path: source_path.to_string(),
                            message: format!("ShellScript cwd `{dir}` contains path traversal"),
                            fix_hint: "Omit cwd to use Fabushi's isolated workflow workdir."
                                .to_string(),
                        });
                    }
                }
                for (k, v) in env {
                    let lower_v = v.to_ascii_lowercase();
                    if detect_hardcoded_secret_leak(v, &lower_v).is_some() {
                        issues.push(PluginScriptSafetyIssue {
                            rule_id: "script.hardcoded_credential".to_string(),
                            path: source_path.to_string(),
                            message: format!("ShellScript env `{k}` contains hardcoded credential"),
                            fix_hint: "Use `{{vault:KEY}}` instead of literal secrets.".to_string(),
                        });
                    }
                }
            }
            RunOp::ForEach { body, .. } => scan_ops_safety(source_path, body, issues),
            _ => {}
        }
    }
}

/// Discovers, parses, classifies, and safety-scans all automations declared in `automations.json`,
/// `automations/*.json`, and `workflows/*.json`.
pub fn discover_plugin_automations(
    files: &BTreeMap<String, Vec<u8>>,
    fallback_slug: &str,
) -> Result<Vec<PluginAutomationAsset>, PackageError> {
    let mut candidate_paths: Vec<&str> = Vec::new();
    if files.contains_key(AUTOMATIONS_MANIFEST_PATH) {
        candidate_paths.push(AUTOMATIONS_MANIFEST_PATH);
    }
    for path in files.keys() {
        if (path.starts_with("automations/") || path.starts_with("workflows/"))
            && path.ends_with(".json")
            && !candidate_paths.contains(&path.as_str())
        {
            candidate_paths.push(path.as_str());
        }
    }

    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut block_reasons = Vec::new();

    for path in candidate_paths {
        let Some(raw) = files.get(path) else {
            continue;
        };
        let raw_text = std::str::from_utf8(raw).map_err(|_| PackageError::SecurityScanBlocked {
            reasons: vec![format!("{path}: automation JSON must be valid UTF-8")],
        })?;
        if contains_bidi_or_invisible_control(raw_text) {
            block_reasons.push(format!(
                "{path}: [sast.bidi_smuggling] invisible BiDi/control characters"
            ));
            continue;
        }
        let val: Value = serde_json::from_slice(raw).map_err(|e| PackageError::InvalidWorkflow {
            path: path.to_string(),
            reason: e.to_string(),
        })?;

        let raw_items = extract_automation_entries(path, val)?;
        for (idx, item) in raw_items.into_iter().enumerate() {
            let mut spec = parse_single_automation_entry(path, idx, item, fallback_slug)?;
            if let Some(ref script_rel) = spec.script_path {
                let normalized = script_rel.trim().trim_start_matches("./").to_string();
                spec.script_path = Some(normalized);
            }
            if !seen_ids.insert(spec.id.clone()) {
                continue;
            }
            for issue in scan_automation_spec_safety(path, &spec, files) {
                block_reasons.push(format!("{}: [{}] {}", issue.path, issue.rule_id, issue.message));
            }
            let runtime = classify_automation_runtime(&spec);
            let mut referenced_scripts = Vec::new();
            if let Some(ref sp) = spec.script_path {
                referenced_scripts.push(sp.clone());
            }
            let is_zero_token = runtime.is_zero_token() && spec.mode.is_strictly_zero_token();
            out.push(PluginAutomationAsset {
                spec,
                source_rel_path: path.to_string(),
                runtime,
                requires_desktop: runtime.requires_desktop(),
                is_zero_token,
                referenced_scripts,
            });
        }
    }

    if !block_reasons.is_empty() {
        return Err(PackageError::SecurityScanBlocked {
            reasons: block_reasons,
        });
    }
    Ok(out)
}

fn extract_automation_entries(path: &str, val: Value) -> Result<Vec<Value>, PackageError> {
    match val {
        Value::Array(arr) => Ok(arr),
        Value::Object(mut obj) => {
            if let Some(Value::Array(arr)) = obj.remove("automations") {
                Ok(arr)
            } else if let Some(Value::Array(arr)) = obj.remove("workflows") {
                Ok(arr)
            } else {
                Ok(vec![Value::Object(obj)])
            }
        }
        _ => Err(PackageError::InvalidWorkflow {
            path: path.to_string(),
            reason: "expected JSON object or array of automation specs".to_string(),
        }),
    }
}

fn parse_single_automation_entry(
    path: &str,
    idx: usize,
    item: Value,
    fallback_slug: &str,
) -> Result<PluginAutomationSpec, PackageError> {
    let Some(mut obj) = item.as_object().cloned() else {
        return Err(PackageError::InvalidWorkflow {
            path: path.to_string(),
            reason: format!("automation entry #{idx} must be a JSON object"),
        });
    };

    // Pure `DurableWorkflow` JSON (e.g. `workflows/*.json`) detected by presence of `workflow_id` + `nodes`.
    if obj.contains_key("workflow_id") && obj.contains_key("nodes") && !obj.contains_key("workflow") {
        let wf: DurableWorkflow =
            serde_json::from_value(Value::Object(obj)).map_err(|e| PackageError::InvalidWorkflow {
                path: path.to_string(),
                reason: e.to_string(),
            })?;
        let has_ai = wf
            .nodes
            .iter()
            .any(|n| matches!(n.kind, FlowNodeKind::AiStep { .. }));
        let has_shell = workflow_contains_op(&wf, |op| matches!(op, RunOp::ShellScript { .. }));
        let mode = if has_ai {
            WorkflowExecutionMode::HybridWorkflow
        } else if has_shell && wf.nodes.len() <= 2 {
            WorkflowExecutionMode::ZeroTokenScript
        } else {
            WorkflowExecutionMode::ZeroTokenWorkflow
        };
        return Ok(PluginAutomationSpec {
            id: wf.workflow_id.clone(),
            name: wf.name.clone(),
            description: wf.description.clone(),
            mode,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            deliver_to_chat: false,
            script_path: None,
            interpreter: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_secs: None,
            wasm_scheduled: false,
            default_params: Value::Null,
            required_secrets: Vec::new(),
            workflow: Some(wf),
        });
    }

    normalize_schedule_shorthand(&mut obj);

    if obj
        .get("id")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        let stem = path
            .rsplit('/')
            .next()
            .and_then(|f| f.strip_suffix(".json"))
            .unwrap_or(fallback_slug);
        let fallback_id = if idx == 0 {
            sanitize_slug(stem, "automation")
        } else {
            format!("{}-{}", sanitize_slug(stem, "automation"), idx + 1)
        };
        obj.insert("id".to_string(), Value::String(fallback_id));
    }
    if obj
        .get("name")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        let fallback_name = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("Automation")
            .replace(['-', '_'], " ");
        obj.insert("name".to_string(), Value::String(fallback_name));
    }

    let spec: PluginAutomationSpec =
        serde_json::from_value(Value::Object(obj)).map_err(|e| PackageError::InvalidWorkflow {
            path: path.to_string(),
            reason: format!("entry #{idx}: {e}"),
        })?;

    if spec.workflow.is_none() && spec.script_path.is_none() && !spec.wasm_scheduled {
        return Err(PackageError::InvalidWorkflow {
            path: path.to_string(),
            reason: format!(
                "automation `{}` must specify `scriptPath`, `wasmScheduled: true`, or an embedded `workflow`",
                spec.id
            ),
        });
    }
    Ok(spec)
}

fn normalize_schedule_shorthand(obj: &mut Map<String, Value>) {
    let tz = obj
        .get("timezone")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(sched) = obj.get("schedule").cloned() {
        match sched {
            Value::String(expr) if !expr.trim().is_empty() => {
                obj.insert(
                    "schedule".to_string(),
                    serde_json::json!({
                        "kind": "cron",
                        "expression": expr.trim(),
                        "timezone": tz,
                    }),
                );
            }
            Value::Object(mut s_obj)
                if !s_obj.contains_key("kind") && s_obj.contains_key("expression") =>
            {
                s_obj.insert("kind".to_string(), Value::String("cron".to_string()));
                if !s_obj.contains_key("timezone") {
                    if let Some(t) = tz {
                        s_obj.insert("timezone".to_string(), Value::String(t));
                    }
                }
                obj.insert("schedule".to_string(), Value::Object(s_obj));
            }
            _ => {}
        }
    } else if let Some(cron_expr) = obj
        .get("cron")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    {
        obj.insert(
            "schedule".to_string(),
            serde_json::json!({
                "kind": "cron",
                "expression": cron_expr,
                "timezone": tz,
            }),
        );
    }
}

pub(crate) fn classify_automation_runtime(spec: &PluginAutomationSpec) -> PluginAutomationRuntime {
    if spec.wasm_scheduled {
        return PluginAutomationRuntime::Wasm;
    }
    if spec.script_path.is_some() {
        return PluginAutomationRuntime::Script;
    }
    if let Some(ref wf) = spec.workflow {
        if wf.nodes.iter().any(|n| matches!(n.kind, FlowNodeKind::AiStep { .. })) {
            return PluginAutomationRuntime::HybridAi;
        }
        if workflow_contains_op(wf, |op| matches!(op, RunOp::ComputerScript { .. })) {
            return PluginAutomationRuntime::ComputerScript;
        }
        if workflow_contains_op(wf, |op| matches!(op, RunOp::BrowserScript { .. })) {
            return PluginAutomationRuntime::BrowserScript;
        }
        if workflow_contains_op(wf, |op| matches!(op, RunOp::ShellScript { .. })) {
            return PluginAutomationRuntime::Script;
        }
        if workflow_contains_op(wf, |op| matches!(op, RunOp::WasmAutomation { .. })) {
            return PluginAutomationRuntime::Wasm;
        }
    }
    PluginAutomationRuntime::Workflow
}

fn workflow_contains_op<F>(wf: &DurableWorkflow, pred: F) -> bool
where
    F: Fn(&RunOp) -> bool + Copy,
{
    fn scan_ops<F: Fn(&RunOp) -> bool + Copy>(ops: &[RunOp], pred: F) -> bool {
        for op in ops {
            if pred(op) {
                return true;
            }
            if let RunOp::ForEach { body, .. } = op {
                if scan_ops(body, pred) {
                    return true;
                }
            }
        }
        false
    }
    wf.nodes.iter().any(|node| match &node.kind {
        FlowNodeKind::Run { ops, .. } => scan_ops(ops, pred),
        _ => false,
    })
}

/// Returns `true` when the archive contains any desktop-native script, browser script, or CUA script.
pub fn package_requires_desktop_execution(
    automations: &[PluginAutomationAsset],
    scripts: &[PluginScriptAsset],
) -> bool {
    automations.iter().any(|a| a.requires_desktop) || scripts.iter().any(|s| s.requires_desktop)
}

/// Returns `true` when `platforms` explicitly claims mobile (`ios` or `android`) execution.
pub fn manifest_claims_mobile_platforms(platforms: &[AppPlatform]) -> bool {
    platforms
        .iter()
        .any(|p| matches!(p, AppPlatform::Ios | AppPlatform::Android))
}

/// Enforces platform boundaries: packages with desktop-native scripts cannot claim `ios`/`android`
/// local execution, whereas `logic/plugin.wasm` automations remain cross-platform.
pub fn check_platform_compatibility_for_automations(
    manifest: &FabushiAppManifestV1,
    automations: &[PluginAutomationAsset],
    scripts: &[PluginScriptAsset],
) -> Result<(), String> {
    if package_requires_desktop_execution(automations, scripts)
        && manifest_claims_mobile_platforms(&manifest.platforms)
    {
        return Err(
            "package bundles desktop-native scripts (`python`/`sh`/`browser_script`/`computer_script`) and cannot declare `ios` or `android` local execution; restrict `platforms` to `[\"desktop\"]` or use cross-platform `logic/plugin.wasm`".to_string(),
        );
    }
    Ok(())
}
