//! Pure-Rust zero-GPUI workflow runtime, scheduling, run-node, and trace UI contracts.
//!
//! Shared between Desktop Workflows Studio, Global Tasks/Schedules UI, and `gpui_telegram_cli`
//! without pulling GPUI or heavy runtime crates into CLI dependencies.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use super::automation_protocol::{
    AUTOMATION_PROTOCOL_VERSION, AutomationArtifactSpec, AutomationExitOutcome,
    AutomationScriptInputSpec, AutomationScriptOutputSpec, ENV_FABUSHI_INPUT, ENV_FABUSHI_OUTPUT,
    ENV_FABUSHI_STATE_FILE, EXIT_CODE_NEEDS_HUMAN, EXIT_CODE_NO_OP, EXIT_CODE_SUCCESS,
    Pep723ScriptMetadataSpec, SCRIPT_STATE_KV_KEY, WorkflowDryRunPermissionSummarySpec,
    parse_pep723_inline_metadata,
};
use super::limits::{INPUT_LIMITS, is_bounded_string};
use super::workflows::WorkflowExecutionTarget;

/// Minimum allowed interval (in seconds) for UI-validated interval schedules.
pub const MIN_WORKFLOW_INTERVAL_SECS: u64 = 10;
/// Maximum allowed interval (in seconds, 365 days) for UI-validated interval schedules.
pub const MAX_WORKFLOW_INTERVAL_SECS: u64 = 31_536_000;

/// Policy when a scheduled workflow run is missed (e.g. macOS laptop was asleep on the 1st of the month).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowMisfirePolicy {
    Skip,
    #[default]
    RunOnceOnWake,
}

impl WorkflowMisfirePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::RunOnceOnWake => "run_once_on_wake",
        }
    }
}

/// Built-in schedule presets exposed in Fabushi Workflows Studio & CLI pickers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSchedulePreset {
    MonthlyFirstNineAmShanghai,
    DailyEightAm,
    DailyNineAm,
    WeekdaysNineAm,
    WeeklyFridayFourPm,
    HourlyOnTheHour,
}

impl WorkflowSchedulePreset {
    pub const ALL: [Self; 6] = [
        Self::MonthlyFirstNineAmShanghai,
        Self::DailyEightAm,
        Self::DailyNineAm,
        Self::WeekdaysNineAm,
        Self::WeeklyFridayFourPm,
        Self::HourlyOnTheHour,
    ];

    pub const fn cron_expression(self) -> &'static str {
        match self {
            Self::MonthlyFirstNineAmShanghai => "0 9 1 * *",
            Self::DailyEightAm => "0 8 * * *",
            Self::DailyNineAm => "0 9 * * *",
            Self::WeekdaysNineAm => "0 9 * * 1-5",
            Self::WeeklyFridayFourPm => "0 16 * * 5",
            Self::HourlyOnTheHour => "0 * * * *",
        }
    }

    pub const fn default_timezone(self) -> &'static str {
        match self {
            Self::MonthlyFirstNineAmShanghai => "Asia/Shanghai",
            Self::DailyEightAm
            | Self::DailyNineAm
            | Self::WeekdaysNineAm
            | Self::WeeklyFridayFourPm
            | Self::HourlyOnTheHour => "UTC",
        }
    }

    pub const fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::MonthlyFirstNineAmShanghai, true) => "每月 1 日 09:00 (Asia/Shanghai)",
            (Self::MonthlyFirstNineAmShanghai, false) => "Monthly 1st 09:00 (Asia/Shanghai)",
            (Self::DailyEightAm, true) => "每天 08:00",
            (Self::DailyEightAm, false) => "Daily 08:00",
            (Self::DailyNineAm, true) => "每天 09:00",
            (Self::DailyNineAm, false) => "Daily 09:00",
            (Self::WeekdaysNineAm, true) => "工作日 09:00",
            (Self::WeekdaysNineAm, false) => "Weekdays 09:00",
            (Self::WeeklyFridayFourPm, true) => "每周五 16:00",
            (Self::WeeklyFridayFourPm, false) => "Weekly Fri 16:00",
            (Self::HourlyOnTheHour, true) => "每小时 :00",
            (Self::HourlyOnTheHour, false) => "Hourly :00",
        }
    }

    pub fn to_schedule_config(self) -> WorkflowScheduleConfig {
        match self {
            Self::MonthlyFirstNineAmShanghai => WorkflowScheduleConfig::Monthly {
                day_of_month: 1,
                hour: 9,
                minute: 0,
                timezone: Some(self.default_timezone().to_string()),
                misfire_policy: WorkflowMisfirePolicy::RunOnceOnWake,
            },
            _ => WorkflowScheduleConfig::Preset {
                preset: self,
                timezone: Some(self.default_timezone().to_string()),
                misfire_policy: WorkflowMisfirePolicy::RunOnceOnWake,
            },
        }
    }
}

/// Pure UI/CLI schedule specification supporting presets, 5-field Cron, Monthly calendars, and Intervals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowScheduleConfig {
    Preset {
        preset: WorkflowSchedulePreset,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(default)]
        misfire_policy: WorkflowMisfirePolicy,
    },
    Cron {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(default)]
        misfire_policy: WorkflowMisfirePolicy,
    },
    Monthly {
        day_of_month: u8,
        hour: u8,
        minute: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(default)]
        misfire_policy: WorkflowMisfirePolicy,
    },
    Interval {
        every_secs: u64,
        #[serde(default)]
        misfire_policy: WorkflowMisfirePolicy,
    },
}

impl WorkflowScheduleConfig {
    /// Canonical default monthly preset (`0 9 1 * *`, `Asia/Shanghai`, `RunOnceOnWake`).
    pub fn monthly_first_shanghai() -> Self {
        Self::Monthly {
            day_of_month: 1,
            hour: 9,
            minute: 0,
            timezone: Some("Asia/Shanghai".to_string()),
            misfire_policy: WorkflowMisfirePolicy::RunOnceOnWake,
        }
    }

    /// Converts this UI schedule configuration into its canonical cron / `@every` expression.
    pub fn to_cron_expression(&self) -> String {
        match self {
            Self::Preset { preset, .. } => preset.cron_expression().to_string(),
            Self::Cron { expression, .. } => expression.trim().to_string(),
            Self::Monthly {
                day_of_month,
                hour,
                minute,
                ..
            } => format!("{minute} {hour} {day_of_month} * *"),
            Self::Interval { every_secs, .. } => format!("@every {every_secs}s"),
        }
    }

    pub fn timezone(&self) -> Option<&str> {
        match self {
            Self::Preset {
                preset, timezone, ..
            } => timezone
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(Some(preset.default_timezone())),
            Self::Cron { timezone, .. } | Self::Monthly { timezone, .. } => {
                timezone.as_deref().filter(|s| !s.trim().is_empty())
            }
            Self::Interval { .. } => None,
        }
    }

    pub fn misfire_policy(&self) -> WorkflowMisfirePolicy {
        match self {
            Self::Preset { misfire_policy, .. }
            | Self::Cron { misfire_policy, .. }
            | Self::Monthly { misfire_policy, .. }
            | Self::Interval { misfire_policy, .. } => *misfire_policy,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_workflow_schedule(self)
    }

    pub fn format_summary(&self, is_zh: bool) -> String {
        match self {
            Self::Preset {
                preset, timezone, ..
            } => {
                let base = preset.label(is_zh);
                match timezone.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(tz) if !base.contains(tz) => format!("{base} ({tz})"),
                    _ => base.to_string(),
                }
            }
            Self::Cron {
                expression,
                timezone,
                ..
            } => {
                let expr = expression.trim();
                match timezone.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(tz) => format!("{expr} ({tz})"),
                    None => expr.to_string(),
                }
            }
            Self::Monthly {
                day_of_month,
                hour,
                minute,
                timezone,
                ..
            } => {
                let tz_suffix = timezone
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|tz| format!(" ({tz})"))
                    .unwrap_or_default();
                if is_zh {
                    format!("每月 {day_of_month} 日 {hour:02}:{minute:02}{tz_suffix}")
                } else {
                    format!("Monthly day {day_of_month} {hour:02}:{minute:02}{tz_suffix}")
                }
            }
            Self::Interval { every_secs, .. } => {
                if *every_secs % 3600 == 0 && *every_secs >= 3600 {
                    let h = every_secs / 3600;
                    if is_zh {
                        format!("每 {h} 小时")
                    } else {
                        format!("Every {h}h")
                    }
                } else if *every_secs % 60 == 0 && *every_secs >= 60 {
                    let m = every_secs / 60;
                    if is_zh {
                        format!("每 {m} 分钟")
                    } else {
                        format!("Every {m}m")
                    }
                } else if is_zh {
                    format!("每 {every_secs} 秒")
                } else {
                    format!("Every {every_secs}s")
                }
            }
        }
    }
}

/// Returns all built-in schedule presets with localized label and cron expression.
pub fn format_workflow_schedule_presets(
    is_zh: bool,
) -> Vec<(WorkflowSchedulePreset, &'static str, &'static str)> {
    WorkflowSchedulePreset::ALL
        .iter()
        .copied()
        .map(|p| (p, p.label(is_zh), p.cron_expression()))
        .collect()
}

/// Validates a [`WorkflowScheduleConfig`] cleanly without external runtime dependencies.
pub fn validate_workflow_schedule(cfg: &WorkflowScheduleConfig) -> Result<(), String> {
    match cfg {
        WorkflowScheduleConfig::Preset { timezone, .. } => {
            if let Some(tz) = timezone.as_deref() {
                validate_iana_timezone(tz)?;
            }
            Ok(())
        }
        WorkflowScheduleConfig::Cron {
            expression,
            timezone,
            ..
        } => {
            validate_cron_expression(expression)?;
            if let Some(tz) = timezone.as_deref() {
                validate_iana_timezone(tz)?;
            }
            Ok(())
        }
        WorkflowScheduleConfig::Monthly {
            day_of_month,
            hour,
            minute,
            timezone,
            ..
        } => {
            if !(1..=31).contains(day_of_month) {
                return Err(format!(
                    "monthly schedule day_of_month must be 1..=31, got {day_of_month}"
                ));
            }
            if *hour > 23 {
                return Err(format!("monthly schedule hour must be 0..=23, got {hour}"));
            }
            if *minute > 59 {
                return Err(format!(
                    "monthly schedule minute must be 0..=59, got {minute}"
                ));
            }
            if let Some(tz) = timezone.as_deref() {
                validate_iana_timezone(tz)?;
            }
            Ok(())
        }
        WorkflowScheduleConfig::Interval { every_secs, .. } => {
            if *every_secs < MIN_WORKFLOW_INTERVAL_SECS || *every_secs > MAX_WORKFLOW_INTERVAL_SECS
            {
                return Err(format!(
                    "interval every_secs must be {MIN_WORKFLOW_INTERVAL_SECS}..={MAX_WORKFLOW_INTERVAL_SECS}, got {every_secs}"
                ));
            }
            Ok(())
        }
    }
}

/// Validates a standard 5-field cron expression (`min hour dom month dow`) or macro (`@monthly`, `@every 1h`).
pub fn validate_cron_expression(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !is_bounded_string(trimmed, INPUT_LIMITS.routine_cron) {
        return Err("cron expression must be non-empty and within length limits".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('@') {
        let lower = rest.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "yearly" | "annually" | "monthly" | "weekly" | "daily" | "midnight" | "hourly"
        ) {
            return Ok(());
        }
        if let Some(dur) = lower.strip_prefix("every ") {
            let dur = dur.trim();
            if dur.len() < 2 {
                return Err(format!("invalid @every duration '{trimmed}'"));
            }
            let (num_part, unit) = dur.split_at(dur.len() - 1);
            let amount = num_part
                .parse::<u64>()
                .map_err(|_| format!("invalid @every amount in '{trimmed}'"))?;
            if amount == 0 || !matches!(unit, "s" | "m" | "h" | "d") {
                return Err(format!("invalid @every unit/amount in '{trimmed}'"));
            }
            return Ok(());
        }
        return Err(format!("unsupported cron macro '{trimmed}'"));
    }

    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron expression must have exactly 5 fields (min hour dom month dow), got {}",
            fields.len()
        ));
    }
    const BOUNDS: [(&str, u32, u32); 5] = [
        ("minute", 0, 59),
        ("hour", 0, 23),
        ("day_of_month", 1, 31),
        ("month", 1, 12),
        ("day_of_week", 0, 7),
    ];
    for (field, (name, min, max)) in fields.iter().zip(BOUNDS.iter()) {
        validate_cron_field(field, name, *min, *max)?;
    }
    Ok(())
}

fn validate_cron_field(field: &str, name: &str, min: u32, max: u32) -> Result<(), String> {
    if field.is_empty() {
        return Err(format!("empty cron {name} field"));
    }
    for part in field.split(',') {
        if part.is_empty() {
            return Err(format!("empty list entry in cron {name} field '{field}'"));
        }
        let (base, step_opt) = match part.split_once('/') {
            Some((b, s)) => (b, Some(s)),
            None => (part, None),
        };
        if let Some(step_raw) = step_opt {
            let step = step_raw
                .parse::<u32>()
                .map_err(|_| format!("invalid step '{step_raw}' in cron {name}"))?;
            if step == 0 || step > max.saturating_sub(min).saturating_add(1) {
                return Err(format!("out-of-range step '{step}' in cron {name}"));
            }
        }
        if base == "*" {
            continue;
        }
        if let Some((start_s, end_s)) = base.split_once('-') {
            let start = start_s
                .parse::<u32>()
                .map_err(|_| format!("invalid range start '{start_s}' in cron {name}"))?;
            let end = end_s
                .parse::<u32>()
                .map_err(|_| format!("invalid range end '{end_s}' in cron {name}"))?;
            if start < min || end > max || start > end {
                return Err(format!(
                    "out-of-range '{start}-{end}' for cron {name} ({min}..={max})"
                ));
            }
        } else {
            let val = base
                .parse::<u32>()
                .map_err(|_| format!("invalid value '{base}' in cron {name}"))?;
            if val < min || val > max {
                return Err(format!(
                    "out-of-range value '{val}' for cron {name} ({min}..={max})"
                ));
            }
        }
    }
    Ok(())
}

/// Validates an IANA timezone identifier string for UI/CLI input safety (e.g. `"Asia/Shanghai"`, `"UTC"`).
pub fn validate_iana_timezone(raw: &str) -> Result<(), String> {
    let tz = raw.trim();
    if tz.is_empty() || tz.len() > 64 {
        return Err("timezone must be 1..=64 characters".to_string());
    }
    if tz.contains("..")
        || tz.starts_with('/')
        || tz.ends_with('/')
        || !tz
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '+' | '-' | ':'))
    {
        return Err(format!("invalid timezone identifier '{tz}'"));
    }
    Ok(())
}

/// Supported key-value operations inside [`WorkflowRunNodeConfig::KvOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKvAction {
    Get,
    Set,
    Dedupe,
}

fn default_true() -> bool {
    true
}

/// Structured configuration for zero-token `WorkflowNodeKind::Run` blocks in UI & CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkflowRunNodeConfig {
    BrowserScript {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script_app_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        script_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_namespace: Option<String>,
        #[serde(default)]
        target: WorkflowExecutionTarget,
        #[serde(default = "default_true")]
        auto_checkpoint_on_protected_page: bool,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    ShellScript {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interpreter: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inline_script: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        program: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
        #[serde(default)]
        allow_workspace_write: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    HttpFetch {
        method: String,
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    ToolCall {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    Transform {
        expression_json: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    KvOp {
        action: WorkflowKvAction,
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    WasmAutomation {
        app_id: String,
        automation_id: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    PluginApp {
        app_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        automation_id: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, String>,
    },
    Sleep {
        duration_ms: u64,
    },
}

impl WorkflowRunNodeConfig {
    pub const fn op_kind_str(&self) -> &'static str {
        match self {
            Self::BrowserScript { .. } => "browser_script",
            Self::ShellScript { .. } => "shell_script",
            Self::HttpFetch { .. } => "http_fetch",
            Self::ToolCall { .. } => "tool_call",
            Self::Transform { .. } => "transform",
            Self::KvOp { .. } => "kv_op",
            Self::WasmAutomation { .. } => "wasm_automation",
            Self::PluginApp { .. } => "plugin_app",
            Self::Sleep { .. } => "sleep",
        }
    }

    pub const fn mode(&self) -> &'static str {
        self.op_kind_str()
    }

    pub const fn is_zero_token(&self) -> bool {
        true
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::BrowserScript {
                script_app_id,
                script_name,
                ..
            } => {
                let has_id = script_app_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                let has_name = script_name
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_id && !has_name {
                    return Err(
                        "browser_script requires either script_app_id or script_name".to_string()
                    );
                }
                Ok(())
            }
            Self::ShellScript {
                inline_script,
                program,
                args,
                ..
            } => {
                let has_inline = inline_script
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                let has_prog = program.as_deref().is_some_and(|s| !s.trim().is_empty());
                if !has_inline && !has_prog {
                    return Err(
                        "shell_script requires either inline_script or program".to_string()
                    );
                }
                let mut combined = String::new();
                if let Some(p) = program.as_deref() {
                    combined.push_str(p);
                    combined.push(' ');
                }
                for a in args {
                    combined.push_str(a);
                    combined.push(' ');
                }
                if let Some(s) = inline_script.as_deref() {
                    combined.push_str(s);
                }
                if contains_external_os_scheduler_reference(&combined) {
                    return Err(
                        "workflow scripts must not install external OS schedulers (launchctl/LaunchAgents/crontab/schtasks/systemd); configure Fabushi's internal workflow schedule instead"
                            .to_string(),
                    );
                }
                Ok(())
            }
            Self::HttpFetch { method, url, .. } => {
                if method.trim().is_empty() || url.trim().is_empty() {
                    return Err("http_fetch requires non-empty method and url".to_string());
                }
                Ok(())
            }
            Self::ToolCall { tool_name, .. } => {
                if tool_name.trim().is_empty() {
                    return Err("tool_call requires non-empty tool_name".to_string());
                }
                Ok(())
            }
            Self::Transform {
                expression_json, ..
            } => {
                if expression_json.trim().is_empty() {
                    return Err("transform requires non-empty expression_json".to_string());
                }
                Ok(())
            }
            Self::KvOp { key, .. } => {
                if key.trim().is_empty() {
                    return Err("kv_op requires non-empty key".to_string());
                }
                Ok(())
            }
            Self::WasmAutomation {
                app_id,
                automation_id,
                ..
            } => {
                if app_id.trim().is_empty() || automation_id.trim().is_empty() {
                    return Err(
                        "wasm_automation requires non-empty app_id and automation_id".to_string(),
                    );
                }
                if app_id.contains("..") || automation_id.contains("..") {
                    return Err("wasm_automation identifiers must not contain `..`".to_string());
                }
                Ok(())
            }
            Self::PluginApp {
                app_id,
                automation_id,
                ..
            } => {
                let app = app_id.trim();
                if app.is_empty() {
                    return Err("plugin_app requires non-empty app_id".to_string());
                }
                if app.contains("..") || app.contains('/') || app.contains('\\') {
                    return Err(
                        "plugin_app app_id must not contain path traversal or separators"
                            .to_string(),
                    );
                }
                if let Some(aid) = automation_id.as_deref() {
                    let trimmed = aid.trim();
                    if trimmed.is_empty()
                        || trimmed.contains("..")
                        || trimmed.contains('/')
                        || trimmed.contains('\\')
                    {
                        return Err(
                            "plugin_app automation_id must be non-empty without path traversal or separators"
                                .to_string(),
                        );
                    }
                }
                Ok(())
            }
            Self::Sleep { duration_ms } => {
                if *duration_ms == 0 {
                    return Err("sleep duration_ms must be > 0".to_string());
                }
                Ok(())
            }
        }
    }
}

/// Detects attempts to escape Fabushi's internal scheduler via host OS timer commands.
pub fn contains_external_os_scheduler_reference(script_text: &str) -> bool {
    let lower = script_text.to_ascii_lowercase();
    const FORBIDDEN: &[&str] = &[
        "launchctl",
        "launchagents",
        "launchdaemons",
        "crontab",
        "schtasks",
        "systemctl enable",
        "systemd-run",
    ];
    FORBIDDEN.iter().any(|pat| lower.contains(pat))
}

/// Per-node execution trace rendered in Desktop Workflows HUD, Cron History, and CLI output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStepTraceSpec {
    pub node_id: String,
    pub node_kind: String,
    pub status: String,
    pub duration_ms: u64,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Top-level execution report contract shared across Desktop Workflows UI, Server API, and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunSummarySpec {
    pub run_id: String,
    pub status: String,
    pub runtime: String,
    #[serde(default)]
    pub llm_tokens_used: u64,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_traces: Vec<WorkflowStepTraceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
}

#[cfg(test)]
#[path = "workflow_runtime_tests.rs"]
mod tests;

