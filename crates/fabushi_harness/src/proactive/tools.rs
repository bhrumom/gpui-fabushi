//! Progressive `FabushiToolCatalog` definitions and trust-boundary-enforced JSON executor
//! for the 5 `fabushi_proactive_*` butler tools.
//!
//! Security & trust-boundary invariants:
//! - LLM tool arguments can NEVER supply `bot_id`, `user_id`, `bypass_quiet_hours`,
//!   `budget_override`, `auto_approve`, or `allowed_roots` (rejected fail-closed after
//!   [`sanitize_tool_arguments`]).
//! - Ownership (`bot_id`, `chat_id`) is ALWAYS bound strictly from host-provided
//!   [`ProactiveToolContext`]; cross-bot `update`/`snooze`/`cancel` is denied fail-closed.
//! - Parameter names avoid TIR `PATH_KEYS` (`path`, `file_path`, `target`, `source`, etc.).

use std::sync::Arc;

use chrono::Utc;
use serde_json::{Value, json};

use crate::proactive::FabushiProactiveService;
use crate::proactive::types::{
    CommitmentKind, CreateCommitmentInput, DEFAULT_CHECK_INTERVAL_SECS, DEFAULT_MAX_CHECKS,
    MAX_ALLOWED_CHECKS, MIN_CHECK_INTERVAL_SECS, OccurrenceKind, Tier0ProbeKind, Tier0ProbeSpec,
    UpdateCommitmentPatch,
};
use crate::security::approval::sanitize_tool_arguments;
use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

/// Scene name activating direct JSON schemas for the proactive butler tools.
pub const PROACTIVE_TOOL_SCENE_NAME: &str = "proactive_butler";

/// Canonical names of the 5 progressive proactive butler tools.
pub const PROACTIVE_TOOL_NAMES: &[&str] = &[
    "fabushi_proactive_schedule",
    "fabushi_proactive_list",
    "fabushi_proactive_update",
    "fabushi_proactive_snooze",
    "fabushi_proactive_cancel",
];

const FORBIDDEN_HOST_AUTHORITY_KEYS: &[&str] = &[
    "botid",
    "userid",
    "bypassquiethours",
    "budgetoverride",
    "autoapprove",
    "allowedroots",
];

/// Host-verified caller context binding proactive tool ownership strictly on the runtime side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProactiveToolContext {
    pub bot_id: String,
    pub chat_id: Option<String>,
}

impl ProactiveToolContext {
    pub fn new(bot_id: impl Into<String>, chat_id: Option<String>) -> Self {
        Self {
            bot_id: bot_id.into(),
            chat_id,
        }
    }
}

/// Canonical schema & progressive tier descriptor for a `fabushi_proactive_*` tool.
#[derive(Debug, Clone)]
pub struct ProactiveToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tier: ToolExposureTier,
    pub tags: Vec<String>,
}

/// Returns `true` if `name` is one of the 5 built-in `fabushi_proactive_*` tools.
pub fn is_proactive_tool(name: &str) -> bool {
    PROACTIVE_TOOL_NAMES.contains(&name.trim())
}

/// Returns the 5 canonical `fabushi_proactive_*` tool specifications.
pub fn proactive_tool_specs() -> Vec<ProactiveToolSpec> {
    let scene_tier = ToolExposureTier::DirectScene {
        scene: PROACTIVE_TOOL_SCENE_NAME.to_string(),
    };
    vec![
        ProactiveToolSpec {
            name: "fabushi_proactive_schedule",
            short_summary: "Schedule a durable zero-token watch, follow-up, or reminder commitment",
            description: "Create a durable proactive commitment so you can monitor long-running jobs, follow up later, or watch a file/URL/workflow at 0 LLM tokens instead of polling in-turn. Enforces per-bot cap (<=32 active), interval >=60s, and max_checks <=100. Ownership is bound automatically by the host.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short human-readable commitment title" },
                    "goal": { "type": "string", "description": "Immutable standing goal describing what success or completion looks like" },
                    "kind": {
                        "type": "string",
                        "enum": ["watch_job", "follow_up", "reminder", "routine", "ambient_goal"],
                        "default": "watch_job"
                    },
                    "occurrence": {
                        "type": "string",
                        "enum": ["once", "recurring"],
                        "default": "once"
                    },
                    "priority": { "type": "integer", "minimum": 1, "maximum": 5, "default": 3 },
                    "probe_kind": {
                        "type": "string",
                        "enum": ["none", "file_path", "http_endpoint", "workflow_run", "activity_topic", "terminal_process", "browser_tab", "custom_host"],
                        "default": "none"
                    },
                    "probe_target": { "type": "string", "description": "File/directory path, public HTTP(S) URL, workflow run_id, or host target to inspect" },
                    "expected_pattern": { "type": "string", "description": "Optional substring marker indicating completion" },
                    "interval_secs": { "type": "integer", "minimum": 60, "default": 300 },
                    "check_in_secs": { "type": "integer", "minimum": 60, "description": "Seconds until first check" },
                    "expires_in_secs": { "type": "integer", "minimum": 60, "description": "Optional TTL seconds before automatic expiration" },
                    "coalesce_key": { "type": "string", "description": "Optional project key so evolving updates coalesce into one living Moment card" },
                    "max_checks": { "type": "integer", "minimum": 1, "maximum": 100, "default": 24 }
                },
                "required": ["title", "goal"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier.clone(),
            tags: vec![
                "proactive".into(),
                "butler".into(),
                "schedule".into(),
                "watch".into(),
                "followup".into(),
                "reminder".into(),
                "跟进".into(),
                "监控".into(),
                "提醒".into(),
            ],
        },
        ProactiveToolSpec {
            name: "fabushi_proactive_list",
            short_summary: "List active or recent proactive commitments and budget status for this bot",
            description: "Inspect your active proactive commitments, watchers, waiting-user checkpoints, and today's remaining proactive budget.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "include_closed": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 32 }
                }
            }),
            read_only: true,
            concurrency_safe: true,
            tier: scene_tier.clone(),
            tags: vec!["proactive".into(), "butler".into(), "list".into(), "agenda".into(), "待办".into()],
        },
        ProactiveToolSpec {
            name: "fabushi_proactive_update",
            short_summary: "Update mutable working notes (`scratch_json`), cadence, or priority on a commitment",
            description: "Update mutable scratch notes, check schedule, priority, or coalesce key on an existing commitment owned by this bot without overwriting its immutable standing goal.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "commitment_id": { "type": "string", "description": "Commitment ID (e.g. pcmt_...)" },
                    "title": { "type": "string" },
                    "priority": { "type": "integer", "minimum": 1, "maximum": 5 },
                    "check_in_secs": { "type": "integer", "minimum": 60 },
                    "scratch_json": { "type": "string", "description": "Valid JSON object storing mutable working notes" },
                    "evidence_refs_json": { "type": "string", "description": "Valid JSON array of evidence references" },
                    "coalesce_key": { "type": "string" },
                    "max_checks": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "required": ["commitment_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier.clone(),
            tags: vec!["proactive".into(), "butler".into(), "update".into(), "scratch".into()],
        },
        ProactiveToolSpec {
            name: "fabushi_proactive_snooze",
            short_summary: "Snooze an active proactive commitment for a specified duration",
            description: "Defer the next check of an active proactive commitment owned by this bot by `duration_secs` (minimum 60 seconds).",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "commitment_id": { "type": "string", "description": "Commitment ID (e.g. pcmt_...)" },
                    "duration_secs": { "type": "integer", "minimum": 60, "default": 3600 }
                },
                "required": ["commitment_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier.clone(),
            tags: vec!["proactive".into(), "butler".into(), "snooze".into(), "稍后提醒".into()],
        },
        ProactiveToolSpec {
            name: "fabushi_proactive_cancel",
            short_summary: "Cancel a proactive commitment that is no longer needed",
            description: "Permanently cancel a proactive commitment owned by this bot so it stops checking and releases its active slot.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "commitment_id": { "type": "string", "description": "Commitment ID (e.g. pcmt_...)" }
                },
                "required": ["commitment_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier,
            tags: vec!["proactive".into(), "butler".into(), "cancel".into(), "取消跟进".into()],
        },
    ]
}

/// Registers all 5 `fabushi_proactive_*` tools into [`FabushiToolCatalog`] idempotently.
pub fn register_proactive_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in proactive_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: spec.tier,
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}

/// Executes one of the 5 `fabushi_proactive_*` tools with strict host-bound trust boundaries.
pub fn execute_proactive_tool(
    service: &Arc<FabushiProactiveService>,
    host_ctx: &ProactiveToolContext,
    tool_name: &str,
    raw_args: &Value,
) -> Result<Value, String> {
    let bot_id = host_ctx.bot_id.trim();
    if bot_id.is_empty() {
        return Err("host ProactiveToolContext.bot_id must be non-empty".to_string());
    }

    // 1. Trust boundary enforcement: reject any LLM attempt to inject host-authority overrides.
    if let Some(forbidden_key) = find_forbidden_authority_key(raw_args, 0) {
        return Err(format!(
            "trust boundary violation: `{forbidden_key}` is host-controlled and cannot be provided in tool arguments"
        ));
    }
    let sanitized = sanitize_tool_arguments(raw_args);
    if !sanitized.stripped_fields.is_empty() {
        return Err(format!(
            "trust boundary violation: forbidden fields rejected: {}",
            sanitized.stripped_fields.join(", ")
        ));
    }
    let args = sanitized.value;

    match tool_name.trim() {
        "fabushi_proactive_schedule" => {
            let title = require_str(&args, "title")?.to_string();
            let goal = require_str(&args, "goal")?.to_string();
            let kind = opt_str(&args, "kind")
                .map(|s| CommitmentKind::parse(&s))
                .unwrap_or(CommitmentKind::WatchJob);
            let occurrence = opt_str(&args, "occurrence")
                .map(|s| OccurrenceKind::parse(&s))
                .unwrap_or(OccurrenceKind::Once);
            let priority = args
                .get("priority")
                .and_then(Value::as_u64)
                .map(|n| n.clamp(1, 5) as u8);
            let probe_kind = opt_str(&args, "probe_kind")
                .map(|s| Tier0ProbeKind::parse(&s))
                .unwrap_or(Tier0ProbeKind::None);
            let probe_target = opt_str(&args, "probe_target").unwrap_or_default();
            let expected_pattern = opt_str(&args, "expected_pattern");
            let interval_secs = args
                .get("interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_CHECK_INTERVAL_SECS);
            if interval_secs < MIN_CHECK_INTERVAL_SECS {
                return Err(format!(
                    "`interval_secs` must be >= {MIN_CHECK_INTERVAL_SECS} seconds"
                ));
            }
            let check_in_secs = args.get("check_in_secs").and_then(Value::as_u64);
            if let Some(secs) = check_in_secs {
                if secs < MIN_CHECK_INTERVAL_SECS {
                    return Err(format!(
                        "`check_in_secs` must be >= {MIN_CHECK_INTERVAL_SECS} seconds"
                    ));
                }
            }
            let expires_in_secs = args.get("expires_in_secs").and_then(Value::as_u64);
            let max_checks = args
                .get("max_checks")
                .and_then(Value::as_u64)
                .map(|n| n as u32)
                .unwrap_or(DEFAULT_MAX_CHECKS);
            if max_checks == 0 || max_checks > MAX_ALLOWED_CHECKS {
                return Err(format!(
                    "`max_checks` must be between 1 and {MAX_ALLOWED_CHECKS}"
                ));
            }
            let coalesce_key = opt_str(&args, "coalesce_key");

            let created = service
                .create_commitment(CreateCommitmentInput {
                    bot_id: bot_id.to_string(),
                    chat_id: host_ctx.chat_id.clone(),
                    title,
                    goal,
                    kind,
                    occurrence,
                    priority,
                    probe: Some(Tier0ProbeSpec {
                        kind: probe_kind,
                        target: probe_target,
                        expected_pattern,
                        interval_secs,
                    }),
                    next_check_at_ms: None,
                    check_in_secs,
                    expires_at_ms: None,
                    expires_in_secs,
                    coalesce_key,
                    max_checks: Some(max_checks),
                    scratch_json: None,
                    evidence_refs_json: None,
                })
                .map_err(|e| e.to_string())?;
            serde_json::to_value(created).map_err(|e| e.to_string())
        }
        "fabushi_proactive_list" => {
            let include_closed = args
                .get("include_closed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 100))
                .unwrap_or(32);
            let commitments = service
                .list_commitments(Some(bot_id), include_closed, limit)
                .map_err(|e| e.to_string())?;
            let budget = service
                .get_budget_snapshot(bot_id)
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "count": commitments.len(),
                "commitments": commitments,
                "budget": budget,
            }))
        }
        "fabushi_proactive_update" => {
            let commitment_id = require_str(&args, "commitment_id")?;
            verify_bot_ownership(service, commitment_id, bot_id)?;
            let max_checks = match args.get("max_checks").and_then(Value::as_u64) {
                Some(n) if n == 0 || n > u64::from(MAX_ALLOWED_CHECKS) => {
                    return Err(format!(
                        "`max_checks` must be between 1 and {MAX_ALLOWED_CHECKS}"
                    ));
                }
                Some(n) => Some(n as u32),
                None => None,
            };
            let next_check_at_ms = match args.get("check_in_secs").and_then(Value::as_u64) {
                Some(secs) if secs < MIN_CHECK_INTERVAL_SECS => {
                    return Err(format!(
                        "`check_in_secs` must be >= {MIN_CHECK_INTERVAL_SECS} seconds"
                    ));
                }
                Some(secs) => Some(
                    Utc::now()
                        .timestamp_millis()
                        .saturating_add(i64::try_from(secs).unwrap_or(300).saturating_mul(1_000)),
                ),
                None => None,
            };
            let patch = UpdateCommitmentPatch {
                title: opt_str(&args, "title"),
                priority: args
                    .get("priority")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 5) as u8),
                probe: None,
                next_check_at_ms,
                expires_at_ms: None,
                scratch_json: opt_str(&args, "scratch_json"),
                evidence_refs_json: opt_str(&args, "evidence_refs_json"),
                coalesce_key: args.get("coalesce_key").map(|_| opt_str(&args, "coalesce_key")),
                max_checks,
                last_summary: None,
            };
            let updated = service
                .update_commitment(commitment_id, patch)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(updated).map_err(|e| e.to_string())
        }
        "fabushi_proactive_snooze" => {
            let commitment_id = require_str(&args, "commitment_id")?;
            verify_bot_ownership(service, commitment_id, bot_id)?;
            let duration_secs = args
                .get("duration_secs")
                .and_then(Value::as_u64)
                .unwrap_or(3_600);
            if duration_secs < MIN_CHECK_INTERVAL_SECS {
                return Err(format!(
                    "`duration_secs` must be >= {MIN_CHECK_INTERVAL_SECS} seconds"
                ));
            }
            let snoozed = service
                .snooze_commitment(commitment_id, duration_secs)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(snoozed).map_err(|e| e.to_string())
        }
        "fabushi_proactive_cancel" => {
            let commitment_id = require_str(&args, "commitment_id")?;
            verify_bot_ownership(service, commitment_id, bot_id)?;
            let cancelled = service
                .cancel_commitment(commitment_id)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(cancelled).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown Fabushi proactive tool `{other}`")),
    }
}

fn verify_bot_ownership(
    service: &FabushiProactiveService,
    commitment_id: &str,
    bot_id: &str,
) -> Result<(), String> {
    let existing = service
        .get_commitment(commitment_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("proactive commitment `{commitment_id}` not found"))?;
    if existing.bot_id != bot_id {
        return Err(format!(
            "trust boundary violation: commitment `{commitment_id}` does not belong to bot `{bot_id}`"
        ));
    }
    Ok(())
}

fn find_forbidden_authority_key(val: &Value, depth: usize) -> Option<String> {
    if depth >= 32 {
        return Some("<nesting_depth_exceeded>".to_string());
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let norm: String = k
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if FORBIDDEN_HOST_AUTHORITY_KEYS.contains(&norm.as_str()) {
                    return Some(k.clone());
                }
                if let Some(nested) = find_forbidden_authority_key(v, depth + 1) {
                    return Some(nested);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_forbidden_authority_key(item, depth + 1)),
        _ => None,
    }
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required non-empty `{key}` parameter"))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
