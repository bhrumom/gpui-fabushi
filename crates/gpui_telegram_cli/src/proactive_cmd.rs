//! Canonical CLI handlers for `fabushi proactive ...` and `fabushi moments ...`.
//!
//! Supports BOTH:
//! - Remote server API mode (`--server` / `--token` / `FABUSHI_SERVER_URL` / `FABUSHI_TOKEN` / saved CLI session)
//!   hitting `/api/v1/fabushi/proactive/*`, `/api/v1/fabushi/moments`, and `/api/v1/fabushi/feed/generate`.
//! - Local `~/.fabushi/fabushi_state.db` mode (`--local`, `--data-dir <DIR>`, or zero-config when no server/token
//!   is configured) backed directly by Layer-1 `fabushi_harness::FabushiProactiveService` & `FabushiFeedService`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::feed::FabushiFeedService;
use fabushi_harness::proactive::{
    CommitmentKind, CreateCommitmentInput, DEFAULT_CHECK_INTERVAL_SECS, FabushiProactiveService,
    OccurrenceKind, ProactiveBudgetSnapshot, ProactiveCheckRun, ProactiveCommitment,
    ProactiveError, Tier0ProbeKind, Tier0ProbeSpec, UpdateCommitmentPatch,
};
use fabushi_harness::scheduler::{FabushiScheduler, SchedulerConfig};
use fabushi_harness::security::{BotPolicyStore, BotRuntimePolicy};
use fabushi_harness::{BrandConfigPaths, BrandEnvResolver, FabushiStateDb};
use gpui_telegram_proto::fabushi_harness_contracts::FabushiFeedGenerateRequest;
use gpui_telegram_proto::fabushi_proactive_contracts::{
    FabushiProactiveBudgetDto, FabushiProactiveCheckRunDto, FabushiProactiveCommitmentDto,
    FabushiProactiveCommitmentResponse, FabushiProactiveCreateRequest,
    FabushiProactiveDreamingResponse, FabushiProactiveListResponse, FabushiProactivePolicyDto,
    FabushiProactivePolicyResponse, FabushiProactiveProbeDto, FabushiProactiveSnoozeRequest,
    FabushiProactiveStatusResponse, FabushiProactiveTriggerResponse,
};
use reqwest::Method;
use serde_json::{Value, json};

use crate::cli_parser::{GlobalOptions, OutputFormat, split_flag_eq};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;

const STATE_DB_FILENAME: &str = "fabushi_state.db";
const LAST_DESKTOP_DATA_DIR_FILENAME: &str = "last_desktop_data_dir.txt";
const DEFAULT_BOT_ID: &str = "777000";
const DEFAULT_SNOOZE_SECS: u64 = 3_600;

const VALUE_FLAGS: &[&str] = &[
    "--bot",
    "--id",
    "--title",
    "--goal",
    "--kind",
    "--occurrence",
    "--priority",
    "--in-secs",
    "--expires-in-secs",
    "--probe-kind",
    "--probe-target",
    "--probe-pattern",
    "--probe-interval",
    "--coalesce-key",
    "--max-checks",
    "--secs",
    "--reason",
    "--quiet-start",
    "--quiet-end",
    "--quiet-tz",
    "--token-cap",
    "--chat-cap",
    "--moment-cap",
    "--cooldown-secs",
    "--limit",
    "--archetype",
    "--commitment-id",
    "--sort",
    "--topic",
    "--data-dir",
    "--chat-id",
];

fn flag_value(args: &[String], names: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let (flag, eq_val) = split_flag_eq(&args[i]);
        if names.contains(&flag) {
            if let Some(v) = eq_val {
                return Some(v.to_string());
            }
            return args.get(i + 1).cloned();
        }
        if eq_val.is_none() && VALUE_FLAGS.contains(&flag) {
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let (flag, eq_val) = split_flag_eq(&args[i]);
        if eq_val.is_none() && names.contains(&flag) {
            return true;
        }
        if eq_val.is_none() && VALUE_FLAGS.contains(&flag) {
            i += 2;
        } else {
            i += 1;
        }
    }
    false
}

fn first_positional(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if raw.starts_with('-') {
            let (flag, eq_val) = split_flag_eq(raw);
            if eq_val.is_none() && VALUE_FLAGS.contains(&flag) {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            return Some(raw.clone());
        }
    }
    None
}

fn parse_u64_flag(args: &[String], names: &[&str]) -> Result<Option<u64>, CliError> {
    match flag_value(args, names) {
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| CliError::Validation(format!("Invalid integer value '{raw}' for {}", names[0]))),
        None => Ok(None),
    }
}

fn parse_u32_flag(args: &[String], names: &[&str]) -> Result<Option<u32>, CliError> {
    match flag_value(args, names) {
        Some(raw) => raw
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| CliError::Validation(format!("Invalid integer value '{raw}' for {}", names[0]))),
        None => Ok(None),
    }
}

fn parse_u8_flag(args: &[String], names: &[&str]) -> Result<Option<u8>, CliError> {
    match flag_value(args, names) {
        Some(raw) => raw
            .trim()
            .parse::<u8>()
            .map(Some)
            .map_err(|_| CliError::Validation(format!("Invalid integer value '{raw}' for {}", names[0]))),
        None => Ok(None),
    }
}

fn parse_usize_flag(args: &[String], names: &[&str]) -> Result<Option<usize>, CliError> {
    match flag_value(args, names) {
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| CliError::Validation(format!("Invalid integer value '{raw}' for {}", names[0]))),
        None => Ok(None),
    }
}

fn render_outcome(opts: &GlobalOptions, data: Value) -> Result<CliOutcome, CliError> {
    if opts.output_format == Some(OutputFormat::Text) {
        Ok(CliOutcome::ok(
            serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string()),
        ))
    } else {
        Ok(CliOutcome::ok(format_json(
            &ok_envelope(data),
            opts.pretty,
        )?))
    }
}

fn percent_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn should_use_local_mode(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    args: &[String],
) -> bool {
    if opts.local || flag_value(args, &["--data-dir"]).is_some() {
        return true;
    }
    if opts.remote || opts.server_explicit || backend.token().is_some() {
        return false;
    }
    true
}

fn read_desktop_breadcrumb_dir(primary_dir: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(primary_dir.join(LAST_DESKTOP_DATA_DIR_FILENAME)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_dir() && candidate.join(STATE_DB_FILENAME).is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn resolve_local_data_dir(explicit: Option<&str>) -> PathBuf {
    if let Some(dir) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(resolved) = BrandEnvResolver::resolve("DATA_DIR") {
        let trimmed = resolved.value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(paths) = BrandConfigPaths::detect() {
        let primary = paths.primary_config_dir();
        if !primary.join(STATE_DB_FILENAME).is_file() {
            if let Some(desktop_dir) = read_desktop_breadcrumb_dir(primary) {
                return desktop_dir;
            }
        }
        return primary.to_path_buf();
    }
    std::env::temp_dir().join(".fabushi")
}

fn open_local_services(
    explicit_dir: Option<&str>,
) -> Result<(Arc<FabushiProactiveService>, Arc<FabushiFeedService>, PathBuf), CliError> {
    let data_dir = resolve_local_data_dir(explicit_dir);
    std::fs::create_dir_all(&data_dir).map_err(|e| {
        CliError::Execution(format!(
            "Failed to create Fabushi data directory '{}': {e}",
            data_dir.display()
        ))
    })?;
    let db_path = data_dir.join(STATE_DB_FILENAME);
    let state_db = Arc::new(FabushiStateDb::open(&db_path).map_err(|e| {
        CliError::Execution(format!(
            "Failed to open FabushiStateDb at '{}': {e}",
            db_path.display()
        ))
    })?);
    let scheduler = Arc::new(FabushiScheduler::new(
        Arc::clone(&state_db),
        SchedulerConfig::default(),
    ));
    let policy_store = Arc::new(BotPolicyStore::new(Arc::clone(&state_db)));
    let feed = Arc::new(FabushiFeedService::new(Arc::clone(&state_db), None));
    let proactive = Arc::new(FabushiProactiveService::new(
        state_db,
        scheduler,
        policy_store,
        Some(Arc::clone(&feed)),
        None,
    ));
    Ok((proactive, feed, data_dir))
}

fn map_local_proactive_err(err: ProactiveError) -> CliError {
    match err {
        ProactiveError::InvalidArgument(msg) => CliError::Validation(msg),
        ProactiveError::NotFound(msg) => CliError::Execution(format!("Not found: {msg}")),
        other => CliError::Execution(other.to_string()),
    }
}

fn policy_to_dto(bot_id: &str, p: BotRuntimePolicy) -> FabushiProactivePolicyDto {
    FabushiProactivePolicyDto {
        bot_id: bot_id.to_string(),
        proactive_enabled: p.proactive_enabled,
        proactive_idle_only: p.proactive_idle_only,
        quiet_hours_enabled: p.quiet_hours_enabled,
        quiet_hours_start_hour: p.quiet_hours_start_hour,
        quiet_hours_end_hour: p.quiet_hours_end_hour,
        quiet_hours_tz: p.quiet_hours_tz,
        daily_proactive_token_cap: p.daily_proactive_token_cap,
        daily_chat_nudge_cap: p.daily_chat_nudge_cap,
        daily_moment_cap: p.daily_moment_cap,
        min_chat_cooldown_secs: p.min_chat_cooldown_secs,
        dreaming_enabled: p.dreaming_enabled,
        allow_autonomous_moments: p.allow_autonomous_moments,
    }
}

fn commitment_to_dto(c: ProactiveCommitment) -> FabushiProactiveCommitmentDto {
    FabushiProactiveCommitmentDto {
        id: c.id,
        bot_id: c.bot_id,
        chat_id: c.chat_id,
        title: c.title,
        goal: c.goal,
        kind: c.kind.as_str().to_string(),
        occurrence: c.occurrence.as_str().to_string(),
        status: c.status.as_str().to_string(),
        priority: c.priority,
        probe: FabushiProactiveProbeDto {
            kind: c.probe.kind.as_str().to_string(),
            target: c.probe.target,
            expected_pattern: c.probe.expected_pattern,
            interval_secs: c.probe.interval_secs,
        },
        next_check_at_ms: c.next_check_at_ms,
        expires_at_ms: c.expires_at_ms,
        last_checked_at_ms: c.last_checked_at_ms,
        last_summary: c.last_summary,
        coalesce_key: c.coalesce_key,
        check_count: c.check_count,
        max_checks: c.max_checks,
        backoff_step: c.backoff_step,
        consecutive_failures: c.consecutive_failures,
        created_at_ms: c.created_at_ms,
        updated_at_ms: c.updated_at_ms,
    }
}

fn budget_to_dto(b: ProactiveBudgetSnapshot) -> FabushiProactiveBudgetDto {
    FabushiProactiveBudgetDto {
        bot_id: b.bot_id,
        day_key: b.day_key,
        tokens_used: b.tokens_used,
        tokens_cap: b.tokens_cap,
        chat_nudges_used: b.chat_nudges_used,
        chat_nudges_cap: b.chat_nudges_cap,
        moments_used: b.moments_used,
        moments_cap: b.moments_cap,
        tier0_checks: b.tier0_checks,
        tier2_llm_wakes: b.tier2_llm_wakes,
        quiet_hours_active: b.quiet_hours_active,
        active_commitments: b.active_commitments,
        waiting_user_commitments: b.waiting_user_commitments,
    }
}

fn run_to_dto(r: ProactiveCheckRun) -> FabushiProactiveCheckRunDto {
    FabushiProactiveCheckRunDto {
        id: r.id,
        commitment_id: r.commitment_id,
        bot_id: r.bot_id,
        tier_reached: r.tier_reached,
        outcome_kind: r.outcome_kind,
        delivery_channel: r.delivery_channel.as_str().to_string(),
        tokens_used: r.tokens_used,
        duration_ms: r.duration_ms,
        detail: r.detail,
        created_at_ms: r.created_at_ms,
    }
}

struct PolicyPatchFlags {
    proactive_enabled: Option<bool>,
    proactive_idle_only: Option<bool>,
    quiet_hours_enabled: Option<bool>,
    quiet_hours_start_hour: Option<u8>,
    quiet_hours_end_hour: Option<u8>,
    quiet_hours_tz: Option<String>,
    daily_proactive_token_cap: Option<u64>,
    daily_chat_nudge_cap: Option<u32>,
    daily_moment_cap: Option<u32>,
    min_chat_cooldown_secs: Option<u64>,
    dreaming_enabled: Option<bool>,
    allow_autonomous_moments: Option<bool>,
}

impl PolicyPatchFlags {
    fn parse(args: &[String]) -> Result<Self, CliError> {
        let enable = has_flag(args, &["--enable"]);
        let disable = has_flag(args, &["--disable"]);
        if enable && disable {
            return Err(CliError::Validation(
                "Cannot combine --enable and --disable".into(),
            ));
        }
        let idle_only = if has_flag(args, &["--idle-only"]) {
            Some(true)
        } else if has_flag(args, &["--no-idle-only"]) {
            Some(false)
        } else {
            None
        };
        let quiet_enabled = if has_flag(args, &["--quiet-enable"]) {
            Some(true)
        } else if has_flag(args, &["--quiet-disable", "--no-quiet-hours"]) {
            Some(false)
        } else {
            None
        };
        let dreaming = if has_flag(args, &["--dreaming"]) {
            Some(true)
        } else if has_flag(args, &["--no-dreaming"]) {
            Some(false)
        } else {
            None
        };
        let auto_moments = if has_flag(args, &["--auto-moments"]) {
            Some(true)
        } else if has_flag(args, &["--no-auto-moments"]) {
            Some(false)
        } else {
            None
        };
        Ok(Self {
            proactive_enabled: if enable {
                Some(true)
            } else if disable {
                Some(false)
            } else {
                None
            },
            proactive_idle_only: idle_only,
            quiet_hours_enabled: quiet_enabled,
            quiet_hours_start_hour: parse_u8_flag(args, &["--quiet-start"])?,
            quiet_hours_end_hour: parse_u8_flag(args, &["--quiet-end"])?,
            quiet_hours_tz: flag_value(args, &["--quiet-tz"]),
            daily_proactive_token_cap: parse_u64_flag(args, &["--token-cap"])?,
            daily_chat_nudge_cap: parse_u32_flag(args, &["--chat-cap"])?,
            daily_moment_cap: parse_u32_flag(args, &["--moment-cap"])?,
            min_chat_cooldown_secs: parse_u64_flag(args, &["--cooldown-secs"])?,
            dreaming_enabled: dreaming,
            allow_autonomous_moments: auto_moments,
        })
    }

    fn has_any_mutation(&self) -> bool {
        self.proactive_enabled.is_some()
            || self.proactive_idle_only.is_some()
            || self.quiet_hours_enabled.is_some()
            || self.quiet_hours_start_hour.is_some()
            || self.quiet_hours_end_hour.is_some()
            || self.quiet_hours_tz.is_some()
            || self.daily_proactive_token_cap.is_some()
            || self.daily_chat_nudge_cap.is_some()
            || self.daily_moment_cap.is_some()
            || self.min_chat_cooldown_secs.is_some()
            || self.dreaming_enabled.is_some()
            || self.allow_autonomous_moments.is_some()
    }

    fn apply_to_dto(&self, dto: &mut FabushiProactivePolicyDto) {
        if let Some(v) = self.proactive_enabled {
            dto.proactive_enabled = v;
        }
        if let Some(v) = self.proactive_idle_only {
            dto.proactive_idle_only = v;
        }
        if let Some(v) = self.quiet_hours_enabled {
            dto.quiet_hours_enabled = v;
        }
        if let Some(v) = self.quiet_hours_start_hour {
            dto.quiet_hours_start_hour = v;
        }
        if let Some(v) = self.quiet_hours_end_hour {
            dto.quiet_hours_end_hour = v;
        }
        if let Some(ref v) = self.quiet_hours_tz {
            dto.quiet_hours_tz = v.clone();
        }
        if let Some(v) = self.daily_proactive_token_cap {
            dto.daily_proactive_token_cap = v;
        }
        if let Some(v) = self.daily_chat_nudge_cap {
            dto.daily_chat_nudge_cap = v;
        }
        if let Some(v) = self.daily_moment_cap {
            dto.daily_moment_cap = v;
        }
        if let Some(v) = self.min_chat_cooldown_secs {
            dto.min_chat_cooldown_secs = v;
        }
        if let Some(v) = self.dreaming_enabled {
            dto.dreaming_enabled = v;
        }
        if let Some(v) = self.allow_autonomous_moments {
            dto.allow_autonomous_moments = v;
        }
    }

    fn apply_to_runtime(&self, p: &mut BotRuntimePolicy) {
        if let Some(v) = self.proactive_enabled {
            p.proactive_enabled = v;
        }
        if let Some(v) = self.proactive_idle_only {
            p.proactive_idle_only = v;
        }
        if let Some(v) = self.quiet_hours_enabled {
            p.quiet_hours_enabled = v;
        }
        if let Some(v) = self.quiet_hours_start_hour {
            p.quiet_hours_start_hour = v;
        }
        if let Some(v) = self.quiet_hours_end_hour {
            p.quiet_hours_end_hour = v;
        }
        if let Some(ref v) = self.quiet_hours_tz {
            p.quiet_hours_tz = v.clone();
        }
        if let Some(v) = self.daily_proactive_token_cap {
            p.daily_proactive_token_cap = v;
        }
        if let Some(v) = self.daily_chat_nudge_cap {
            p.daily_chat_nudge_cap = v;
        }
        if let Some(v) = self.daily_moment_cap {
            p.daily_moment_cap = v;
        }
        if let Some(v) = self.min_chat_cooldown_secs {
            p.min_chat_cooldown_secs = v;
        }
        if let Some(v) = self.dreaming_enabled {
            p.dreaming_enabled = v;
        }
        if let Some(v) = self.allow_autonomous_moments {
            p.allow_autonomous_moments = v;
        }
    }
}

fn parse_schedule_request(args: &[String]) -> Result<FabushiProactiveCreateRequest, CliError> {
    let title = flag_value(args, &["--title"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::Validation("Missing required --title <text>".into()))?;
    let goal = flag_value(args, &["--goal"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::Validation("Missing required --goal <text>".into()))?;
    let kind = flag_value(args, &["--kind"]).unwrap_or_else(|| "follow_up".to_string());
    let occurrence = flag_value(args, &["--occurrence"]);
    let priority = parse_u8_flag(args, &["--priority"])?;
    let check_in_secs = parse_u64_flag(args, &["--in-secs"])?;
    let expires_in_secs = parse_u64_flag(args, &["--expires-in-secs"])?;
    let max_checks = parse_u32_flag(args, &["--max-checks"])?;
    let coalesce_key = flag_value(args, &["--coalesce-key"]);
    let bot_id = flag_value(args, &["--bot"]);
    let chat_id = flag_value(args, &["--chat-id"]);

    let probe_kind = flag_value(args, &["--probe-kind"]);
    let probe_target = flag_value(args, &["--probe-target"]);
    let probe_pattern = flag_value(args, &["--probe-pattern"]);
    let probe_interval = parse_u64_flag(args, &["--probe-interval"])?;
    let probe = if probe_kind.is_some()
        || probe_target.is_some()
        || probe_pattern.is_some()
        || probe_interval.is_some()
    {
        Some(FabushiProactiveProbeDto {
            kind: probe_kind.unwrap_or_else(|| "none".to_string()),
            target: probe_target.unwrap_or_default(),
            expected_pattern: probe_pattern,
            interval_secs: probe_interval.unwrap_or(DEFAULT_CHECK_INTERVAL_SECS),
        })
    } else {
        None
    };

    Ok(FabushiProactiveCreateRequest {
        bot_id,
        chat_id,
        title,
        goal,
        kind,
        occurrence,
        priority,
        probe,
        check_in_secs,
        next_check_at_ms: None,
        expires_in_secs,
        coalesce_key,
        max_checks,
    })
}

/// Executes `fabushi proactive <subcommand> [args...]` against remote server API or local SQLite.
pub async fn execute_proactive_command(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    subcommand: &str,
    args: &[String],
) -> Result<CliOutcome, CliError> {
    if should_use_local_mode(opts, backend, args) {
        let val = execute_proactive_local(subcommand, args).await?;
        return render_outcome(opts, val);
    }
    let val = execute_proactive_remote(backend, subcommand, args).await?;
    render_outcome(opts, val)
}

async fn execute_proactive_remote(
    backend: &FabushiBackendClient,
    subcommand: &str,
    args: &[String],
) -> Result<Value, CliError> {
    let http = backend.http_client()?;
    let token = backend.require_token()?;

    match subcommand {
        "status" => {
            let mut q = Vec::new();
            if let Some(bot) = flag_value(args, &["--bot"]) {
                q.push(("bot_id", bot));
            }
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/proactive/status",
                Some(token),
                None,
                &q,
            )
            .await
        }
        "budget" => {
            let mut q = Vec::new();
            if let Some(bot) = flag_value(args, &["--bot"]) {
                q.push(("bot_id", bot));
            }
            let status = http
                .request_json(
                    Method::GET,
                    "/api/v1/fabushi/proactive/status",
                    Some(token),
                    None,
                    &q,
                )
                .await?;
            Ok(status.get("budget").cloned().unwrap_or(status))
        }
        "agenda" | "list" => {
            let mut q = Vec::new();
            if let Some(bot) = flag_value(args, &["--bot"]) {
                q.push(("bot_id", bot));
            }
            if has_flag(args, &["--all"]) {
                q.push(("include_closed", "true".to_string()));
            }
            if let Some(limit) = parse_usize_flag(args, &["--limit"])? {
                q.push(("limit", limit.to_string()));
            }
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/proactive/commitments",
                Some(token),
                None,
                &q,
            )
            .await
        }
        "schedule" | "create" => {
            let req = parse_schedule_request(args)?;
            let body = serde_json::to_value(&req)
                .map_err(|e| CliError::Validation(format!("Failed serializing request: {e}")))?;
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/proactive/commitments",
                Some(token),
                Some(&body),
                &[],
            )
            .await
        }
        "snooze" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let duration_secs = parse_u64_flag(args, &["--secs"])?.unwrap_or(DEFAULT_SNOOZE_SECS);
            let req = FabushiProactiveSnoozeRequest {
                duration_secs,
                reason: flag_value(args, &["--reason"]),
            };
            let body = serde_json::to_value(&req)
                .map_err(|e| CliError::Validation(format!("Failed serializing snooze: {e}")))?;
            let path = format!(
                "/api/v1/fabushi/proactive/commitments/{}/snooze",
                percent_encode_segment(id.trim())
            );
            http.request_json(Method::POST, &path, Some(token), Some(&body), &[])
                .await
        }
        "cancel" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let path = format!(
                "/api/v1/fabushi/proactive/commitments/{}/cancel",
                percent_encode_segment(id.trim())
            );
            http.request_json(Method::POST, &path, Some(token), None, &[])
                .await
        }
        "trigger" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let path = format!(
                "/api/v1/fabushi/proactive/commitments/{}/trigger",
                percent_encode_segment(id.trim())
            );
            http.request_json(Method::POST, &path, Some(token), None, &[])
                .await
        }
        "dreaming" => {
            let mut q = Vec::new();
            if let Some(bot) = flag_value(args, &["--bot"]) {
                q.push(("bot_id", bot));
            }
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/proactive/dreaming",
                Some(token),
                None,
                &q,
            )
            .await
        }
        "policy" => {
            let patch = PolicyPatchFlags::parse(args)?;
            let mut q = Vec::new();
            if let Some(bot) = flag_value(args, &["--bot"]) {
                q.push(("bot_id", bot));
            }
            let current_val = http
                .request_json(
                    Method::GET,
                    "/api/v1/fabushi/proactive/policy",
                    Some(token),
                    None,
                    &q,
                )
                .await?;
            if !patch.has_any_mutation() {
                return Ok(current_val);
            }
            let mut current: FabushiProactivePolicyResponse = serde_json::from_value(current_val)
                .map_err(|e| CliError::Execution(format!("Invalid policy response: {e}")))?;
            patch.apply_to_dto(&mut current.policy);
            let body = serde_json::to_value(&current.policy)
                .map_err(|e| CliError::Validation(format!("Failed serializing policy: {e}")))?;
            http.request_json(
                Method::PUT,
                "/api/v1/fabushi/proactive/policy",
                Some(token),
                Some(&body),
                &[],
            )
            .await
        }
        other => Err(CliError::UnknownCommand(format!(
            "Unknown subcommand 'proactive {other}'. Run 'fabushi proactive --help' for usage."
        ))),
    }
}

async fn execute_proactive_local(subcommand: &str, args: &[String]) -> Result<Value, CliError> {
    let data_dir_arg = flag_value(args, &["--data-dir"]);
    let (proactive, _, _) = open_local_services(data_dir_arg.as_deref())?;
    let bot_id = flag_value(args, &["--bot"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BOT_ID.to_string());

    match subcommand {
        "status" => {
            let policy = policy_to_dto(&bot_id, proactive.get_policy(&bot_id));
            let budget = budget_to_dto(
                proactive
                    .get_budget_snapshot(&bot_id)
                    .map_err(map_local_proactive_err)?,
            );
            let commitments = proactive
                .list_commitments(Some(&bot_id), false, 50)
                .map_err(map_local_proactive_err)?
                .into_iter()
                .map(commitment_to_dto)
                .collect();
            let recent_runs = proactive
                .list_recent_runs(Some(&bot_id), 25)
                .map_err(map_local_proactive_err)?
                .into_iter()
                .map(run_to_dto)
                .collect();
            serde_json::to_value(FabushiProactiveStatusResponse {
                policy,
                budget,
                commitments,
                recent_runs,
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "budget" => {
            let budget = budget_to_dto(
                proactive
                    .get_budget_snapshot(&bot_id)
                    .map_err(map_local_proactive_err)?,
            );
            serde_json::to_value(budget).map_err(|e| CliError::Execution(e.to_string()))
        }
        "agenda" | "list" => {
            let bot_filter = flag_value(args, &["--bot"]);
            let include_closed = has_flag(args, &["--all"]);
            let limit = parse_usize_flag(args, &["--limit"])?.unwrap_or(50).clamp(1, 200);
            let commitments = proactive
                .list_commitments(bot_filter.as_deref(), include_closed, limit)
                .map_err(map_local_proactive_err)?
                .into_iter()
                .map(commitment_to_dto)
                .collect();
            serde_json::to_value(FabushiProactiveListResponse { commitments })
                .map_err(|e| CliError::Execution(e.to_string()))
        }
        "schedule" | "create" => {
            let req = parse_schedule_request(args)?;
            let input = CreateCommitmentInput {
                bot_id: req.bot_id.unwrap_or_else(|| DEFAULT_BOT_ID.to_string()),
                chat_id: req.chat_id,
                title: req.title,
                goal: req.goal,
                kind: CommitmentKind::parse(&req.kind),
                occurrence: req
                    .occurrence
                    .as_deref()
                    .map(OccurrenceKind::parse)
                    .unwrap_or(OccurrenceKind::Once),
                priority: req.priority,
                probe: req.probe.map(|p| Tier0ProbeSpec {
                    kind: Tier0ProbeKind::parse(&p.kind),
                    target: p.target,
                    expected_pattern: p.expected_pattern,
                    interval_secs: p.interval_secs,
                }),
                next_check_at_ms: req.next_check_at_ms,
                check_in_secs: req.check_in_secs,
                expires_at_ms: None,
                expires_in_secs: req.expires_in_secs,
                coalesce_key: req.coalesce_key,
                max_checks: req.max_checks,
                scratch_json: None,
                evidence_refs_json: None,
            };
            let created = proactive
                .create_commitment(input)
                .map_err(map_local_proactive_err)?;
            serde_json::to_value(FabushiProactiveCommitmentResponse {
                commitment: commitment_to_dto(created),
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "snooze" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let duration_secs = parse_u64_flag(args, &["--secs"])?.unwrap_or(DEFAULT_SNOOZE_SECS);
            let mut snoozed = proactive
                .snooze_commitment(id.trim(), duration_secs)
                .map_err(map_local_proactive_err)?;
            if let Some(reason) = flag_value(args, &["--reason"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                if let Ok(updated) = proactive.update_commitment(
                    &snoozed.id,
                    UpdateCommitmentPatch {
                        last_summary: Some(Some(reason)),
                        ..Default::default()
                    },
                ) {
                    snoozed = updated;
                }
            }
            serde_json::to_value(FabushiProactiveCommitmentResponse {
                commitment: commitment_to_dto(snoozed),
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "cancel" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let cancelled = proactive
                .cancel_commitment(id.trim())
                .map_err(map_local_proactive_err)?;
            serde_json::to_value(FabushiProactiveCommitmentResponse {
                commitment: commitment_to_dto(cancelled),
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "trigger" => {
            let id = flag_value(args, &["--id"])
                .or_else(|| first_positional(args))
                .ok_or_else(|| CliError::Validation("Missing commitment <id>".into()))?;
            let report = proactive
                .evaluate_commitment_now(id.trim())
                .await
                .map_err(map_local_proactive_err)?;
            serde_json::to_value(FabushiProactiveTriggerResponse {
                commitment: commitment_to_dto(report.commitment),
                tier_reached: report.tier_reached,
                outcome_kind: report.outcome_kind,
                delivery_channel: report.delivery_channel.as_str().to_string(),
                detail: report.detail,
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "dreaming" => {
            let bot_filter = flag_value(args, &["--bot"]);
            let report = proactive
                .run_dreaming_now(bot_filter.as_deref())
                .await
                .map_err(map_local_proactive_err)?;
            serde_json::to_value(FabushiProactiveDreamingResponse {
                expired_commitments: report.expired_commitments,
                pruned_logs: report.pruned_logs,
                published_moment_id: report.published_moment_id,
                summary: report.summary,
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        "policy" => {
            let patch = PolicyPatchFlags::parse(args)?;
            let saved = if patch.has_any_mutation() {
                proactive
                    .update_policy(&bot_id, |p| patch.apply_to_runtime(p))
                    .map_err(map_local_proactive_err)?
            } else {
                proactive.get_policy(&bot_id)
            };
            serde_json::to_value(FabushiProactivePolicyResponse {
                policy: policy_to_dto(&bot_id, saved),
            })
            .map_err(|e| CliError::Execution(e.to_string()))
        }
        other => Err(CliError::UnknownCommand(format!(
            "Unknown subcommand 'proactive {other}'. Run 'fabushi proactive --help' for usage."
        ))),
    }
}

/// Executes `fabushi moments <list|generate> [args...]` against remote server API or local SQLite.
pub async fn execute_moments_command(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    subcommand: &str,
    args: &[String],
) -> Result<CliOutcome, CliError> {
    if should_use_local_mode(opts, backend, args) {
        let val = execute_moments_local(subcommand, args)?;
        return render_outcome(opts, val);
    }
    let val = execute_moments_remote(backend, subcommand, args).await?;
    render_outcome(opts, val)
}

async fn execute_moments_remote(
    backend: &FabushiBackendClient,
    subcommand: &str,
    args: &[String],
) -> Result<Value, CliError> {
    let http = backend.http_client()?;
    let token = backend.require_token()?;

    match subcommand {
        "list" => {
            let mut q = Vec::new();
            if let Some(limit) = parse_usize_flag(args, &["--limit"])? {
                q.push(("limit", limit.to_string()));
            }
            if let Some(arch) = flag_value(args, &["--archetype"]) {
                q.push(("butler_archetype", arch));
            }
            if let Some(cid) = flag_value(args, &["--commitment-id"]) {
                q.push(("commitment_id", cid));
            }
            if let Some(sort) = flag_value(args, &["--sort"]) {
                q.push(("sort", sort));
            }
            if let Some(bot) = flag_value(args, &["--bot"]) {
                let clean = bot.trim().strip_prefix("bot:").unwrap_or(bot.trim());
                if clean.parse::<i64>().is_ok() {
                    q.push(("author_bot_id", clean.to_string()));
                } else {
                    q.push(("author_id", bot));
                }
            }
            http.request_json(Method::GET, "/api/v1/fabushi/moments", Some(token), None, &q)
                .await
        }
        "generate" => {
            let bot_id = match flag_value(args, &["--bot"]) {
                Some(raw) => {
                    let clean = raw.trim().strip_prefix("bot:").unwrap_or(raw.trim());
                    let parsed = clean.parse::<i64>().map_err(|_| {
                        CliError::Validation(format!(
                            "Invalid --bot id '{raw}': expected a numeric bot user ID (e.g. 777000)"
                        ))
                    })?;
                    Some(parsed)
                }
                None => None,
            };
            let req = FabushiFeedGenerateRequest {
                topic_instruction: flag_value(args, &["--topic"]),
                brief_text: None,
                preferred_language: None,
                bot_id,
            };
            let body = serde_json::to_value(&req)
                .map_err(|e| CliError::Validation(format!("Failed serializing request: {e}")))?;
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/feed/generate",
                Some(token),
                Some(&body),
                &[],
            )
            .await
        }
        other => Err(CliError::UnknownCommand(format!(
            "Unknown subcommand 'moments {other}'. Run 'fabushi moments --help' for usage."
        ))),
    }
}

fn execute_moments_local(subcommand: &str, args: &[String]) -> Result<Value, CliError> {
    let data_dir_arg = flag_value(args, &["--data-dir"]);
    match subcommand {
        "list" => {
            let (_, feed, data_dir) = open_local_services(data_dir_arg.as_deref())?;
            let limit = parse_usize_flag(args, &["--limit"])?.unwrap_or(30).clamp(1, 200);
            let archetype_filter = flag_value(args, &["--archetype"])
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let bot_filter = flag_value(args, &["--bot"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let ranked = feed
                .list_ranked_posts(limit.saturating_mul(2).min(200))
                .map_err(|e| CliError::Execution(format!("Failed reading local Moments: {e}")))?;
            let posts: Vec<Value> = ranked
                .into_iter()
                .map(|item| item.post)
                .filter(|post| {
                    if let Some(ref arch) = archetype_filter {
                        let cat_match = post.category.eq_ignore_ascii_case(arch);
                        let why_match = post
                            .why_shown
                            .to_ascii_lowercase()
                            .contains(arch.as_str());
                        if !cat_match && !why_match {
                            return false;
                        }
                    }
                    if let Some(ref bid) = bot_filter {
                        let clean = bid.strip_prefix("bot:").unwrap_or(bid);
                        let id_match = post
                            .author_id
                            .as_deref()
                            .is_some_and(|aid| aid == bid || aid == format!("bot:{clean}"));
                        let num_match = clean
                            .parse::<i64>()
                            .ok()
                            .is_some_and(|n| post.author_bot_id == Some(n));
                        if !id_match && !num_match {
                            return false;
                        }
                    }
                    true
                })
                .take(limit)
                .filter_map(|p| serde_json::to_value(p).ok())
                .collect();
            let total = posts.len();
            Ok(json!({
                "posts": posts,
                "total": total,
                "source": "local_state_db",
                "data_dir": data_dir.display().to_string(),
            }))
        }
        "generate" => Err(CliError::Execution(
            "On-demand Moment generation requires an active server LLM provider or Fabushi Desktop runtime. Pass '--server <URL> --token <TOKEN>' (or set FABUSHI_SERVER_URL / FABUSHI_TOKEN).".into(),
        )),
        other => Err(CliError::UnknownCommand(format!(
            "Unknown subcommand 'moments {other}'. Run 'fabushi moments --help' for usage."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proactive_cli_local_sqlite_lifecycle_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir_str = tmp.path().display().to_string();
        let mut opts = GlobalOptions::from_env();
        opts.local = true;
        opts.output_format = Some(OutputFormat::Json);
        let backend = FabushiBackendClient::from_options(&opts);

        // 1. Schedule a commitment locally.
        let sched = execute_proactive_command(
            &opts,
            &backend,
            "schedule",
            &[
                "--data-dir".into(),
                dir_str.clone(),
                "--bot".into(),
                "777000".into(),
                "--title".into(),
                "Watch build log".into(),
                "--goal".into(),
                "Notify when build finishes".into(),
                "--kind".into(),
                "watch_job".into(),
                "--in-secs".into(),
                "120".into(),
                "--coalesce-key".into(),
                "build:main".into(),
            ],
        )
        .await
        .expect("schedule local commitment");
        let sched_json: Value = serde_json::from_str(&sched.stdout).expect("parse schedule json");
        let cid = sched_json["data"]["commitment"]["id"]
            .as_str()
            .expect("commitment id")
            .to_string();
        assert_eq!(sched_json["data"]["commitment"]["title"], "Watch build log");

        // 2. Agenda & status & budget see the commitment.
        let agenda = execute_proactive_command(
            &opts,
            &backend,
            "agenda",
            &["--data-dir".into(), dir_str.clone(), "--bot".into(), "777000".into()],
        )
        .await
        .expect("agenda");
        let agenda_json: Value = serde_json::from_str(&agenda.stdout).unwrap();
        assert_eq!(agenda_json["data"]["commitments"].as_array().unwrap().len(), 1);

        let budget = execute_proactive_command(
            &opts,
            &backend,
            "budget",
            &["--data-dir".into(), dir_str.clone(), "--bot".into(), "777000".into()],
        )
        .await
        .expect("budget");
        let budget_json: Value = serde_json::from_str(&budget.stdout).unwrap();
        assert_eq!(budget_json["data"]["active_commitments"], 1);

        // 3. Policy update & readback.
        let pol = execute_proactive_command(
            &opts,
            &backend,
            "policy",
            &[
                "--data-dir".into(),
                dir_str.clone(),
                "--bot".into(),
                "777000".into(),
                "--quiet-start".into(),
                "22".into(),
                "--quiet-end".into(),
                "7".into(),
                "--token-cap".into(),
                "42000".into(),
                "--chat-cap".into(),
                "3".into(),
                "--moment-cap".into(),
                "2".into(),
            ],
        )
        .await
        .expect("policy update");
        let pol_json: Value = serde_json::from_str(&pol.stdout).unwrap();
        assert_eq!(pol_json["data"]["policy"]["quiet_hours_start_hour"], 22);
        assert_eq!(pol_json["data"]["policy"]["daily_proactive_token_cap"], 42_000);
        assert_eq!(pol_json["data"]["policy"]["daily_moment_cap"], 2);

        // 4. Snooze, trigger, dreaming, and cancel.
        let snoozed = execute_proactive_command(
            &opts,
            &backend,
            "snooze",
            &[
                cid.clone(),
                "--data-dir".into(),
                dir_str.clone(),
                "--secs".into(),
                "1800".into(),
                "--reason".into(),
                "Later".into(),
            ],
        )
        .await
        .expect("snooze");
        let snoozed_json: Value = serde_json::from_str(&snoozed.stdout).unwrap();
        assert_eq!(snoozed_json["data"]["commitment"]["status"], "snoozed");

        let triggered = execute_proactive_command(
            &opts,
            &backend,
            "trigger",
            &[cid.clone(), "--data-dir".into(), dir_str.clone()],
        )
        .await
        .expect("trigger");
        let trig_json: Value = serde_json::from_str(&triggered.stdout).unwrap();
        assert_eq!(trig_json["data"]["commitment"]["id"], cid);

        let dreamed = execute_proactive_command(
            &opts,
            &backend,
            "dreaming",
            &["--data-dir".into(), dir_str.clone(), "--bot".into(), "777000".into()],
        )
        .await
        .expect("dreaming");
        let dream_json: Value = serde_json::from_str(&dreamed.stdout).unwrap();
        assert!(dream_json["data"]["summary"].as_str().is_some());

        let cancelled = execute_proactive_command(
            &opts,
            &backend,
            "cancel",
            &[cid.clone(), "--data-dir".into(), dir_str.clone()],
        )
        .await
        .expect("cancel");
        let cancel_json: Value = serde_json::from_str(&cancelled.stdout).unwrap();
        assert_eq!(cancel_json["data"]["commitment"]["status"], "cancelled");

        // 5. Local moments list works cleanly even when empty.
        let moments = execute_moments_command(
            &opts,
            &backend,
            "list",
            &["--data-dir".into(), dir_str, "--limit".into(), "10".into()],
        )
        .await
        .expect("local moments list");
        let moments_json: Value = serde_json::from_str(&moments.stdout).unwrap();
        assert_eq!(moments_json["data"]["source"], "local_state_db");
    }
}
