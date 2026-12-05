//! Fabushi Usage, Credits, Storage & Machine Resource telemetry models and compact GPUI views.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::Path;

use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, Utc};
use gpui::*;
use gpui_telegram_client::net::HermesUsageSummaryDto;
pub const WORKFLOWS_USAGE_ID: &str = "workflows";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsTotals {
    pub uncached_input: Option<u64>,
    pub cached_input: Option<u64>,
    pub cache_creation: Option<u64>,
    pub output: Option<u64>,
    pub processed_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub sessions: usize,
    pub user_messages: usize,
    pub assistant_messages: usize,
    pub turns: usize,
    pub missing_usage_turns: usize,
    pub unpriced_records: usize,
    pub incomplete_records: usize,
}

impl Default for AnalyticsTotals {
    fn default() -> Self {
        Self {
            uncached_input: None,
            cached_input: None,
            cache_creation: None,
            output: None,
            processed_tokens: 0,
            estimated_cost_usd: None,
            sessions: 0,
            user_messages: 0,
            assistant_messages: 0,
            turns: 0,
            missing_usage_turns: 0,
            unpriced_records: 0,
            incomplete_records: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsDay {
    pub date: String,
    #[serde(flatten)]
    pub totals: AnalyticsTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsModel {
    pub provider: String,
    pub model: String,
    pub share: f64,
    #[serde(flatten)]
    pub totals: AnalyticsTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsAgent {
    pub agent_id: String,
    pub share: f64,
    #[serde(flatten)]
    pub totals: AnalyticsTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsProviderDay {
    pub date: String,
    pub provider: String,
    pub processed_tokens: u64,
    pub cached_input: Option<u64>,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsSkill {
    pub skill: String,
    pub loads: usize,
    pub tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub agents: usize,
    pub share: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostAnalytics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub start_date: String,
    pub end_date: String,
    pub time_zone: String,
    pub collection_started_at: String,
    pub updated_at: Option<String>,
    pub totals: AnalyticsTotals,
    pub daily: Vec<AnalyticsDay>,
    pub models: Vec<AnalyticsModel>,
    pub agents: Vec<AnalyticsAgent>,
    pub provider_daily: Vec<AnalyticsProviderDay>,
    pub skills: Vec<AnalyticsSkill>,
}
use serde::{Deserialize, Serialize};

use crate::i18n::tr_str;
use crate::theme::openbot_palette::OpenBotPalette;

/// Legacy host analytics hook (unified Fabushi collects live usage via `FabushiLocalHarness`).
pub fn load_openbot_host_analytics_scoped(
    _data_dir: &Path,
    _range_days: u32,
    _agent_id: Option<&str>,
    _provider_filter: Option<&str>,
) -> Option<HostAnalytics> {
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryViewMode {
    #[default]
    Mosaic,
    List,
}

impl LibraryViewMode {
    pub const ALL: [Self; 2] = [Self::Mosaic, Self::List];
    pub const ALL_STRS: [&'static str; 2] = ["mosaic", "list"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mosaic => "mosaic",
            Self::List => "list",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderNode {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub item_count: usize,
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFileItem {
    pub id: String,
    pub name: String,
    pub folder_id: Option<String>,
    pub mime_type: String,
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUsageMetrics {
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub agents_bytes: u64,
    pub media_bytes: u64,
    pub database_bytes: u64,
}

impl StorageUsageMetrics {
    pub fn used_ratio(&self) -> f32 {
        if self.quota_bytes == 0 {
            0.0
        } else {
            ((self.used_bytes as f64) / (self.quota_bytes as f64)).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineResourcesMetrics {
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    #[serde(default)]
    pub cpu_cores: u32,
    #[serde(default)]
    pub memory_used_bytes: u64,
    #[serde(default)]
    pub memory_total_bytes: u64,
    #[serde(default)]
    pub disk_used_bytes: u64,
    #[serde(default)]
    pub disk_total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes_opt: Option<u64>,
    #[serde(default)]
    pub sampled: bool,
}

impl MachineResourcesMetrics {
    pub fn cpu_percent_or_zero(&self) -> f32 {
        self.cpu_percent.unwrap_or(0.0).clamp(0.0, 100.0)
    }

    pub fn memory_percent(&self) -> Option<f32> {
        if self.memory_total_bytes == 0 {
            None
        } else {
            Some(
                ((self.memory_used_bytes as f64 / self.memory_total_bytes as f64) * 100.0)
                    .clamp(0.0, 100.0) as f32,
            )
        }
    }

    pub fn disk_percent(&self) -> Option<f32> {
        if self.disk_total_bytes == 0 {
            return None;
        }
        let free = self.disk_free_bytes();
        let denom = self.disk_used_bytes.saturating_add(free);
        let ratio = if denom > 0 {
            self.disk_used_bytes as f64 / denom as f64
        } else {
            self.disk_used_bytes as f64 / self.disk_total_bytes as f64
        };
        Some((ratio * 100.0).clamp(0.0, 100.0) as f32)
    }

    pub fn disk_free_bytes(&self) -> u64 {
        self.disk_free_bytes_opt
            .unwrap_or_else(|| self.disk_total_bytes.saturating_sub(self.disk_used_bytes))
    }

    /// Binary GiB/MiB formatter (OpenBot `format.fileSize`, used for Memory: `6.7 GB / 8.0 GB`).
    pub fn format_bytes_gb(bytes: u64) -> String {
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        const MIB: f64 = 1024.0 * 1024.0;
        if bytes as f64 >= GIB {
            format!("{:.1} GB", bytes as f64 / GIB)
        } else if bytes as f64 >= MIB {
            format!("{:.0} MB", bytes as f64 / MIB)
        } else {
            format!("{bytes} B")
        }
    }

    /// Decimal GB/MB formatter (OpenBot `format.diskSize` & macOS Finder, used for Disk: `234.7 GB / 245.1 GB`).
    pub fn format_disk_bytes_gb(bytes: u64) -> String {
        const GB: f64 = 1_000_000_000.0;
        const MB: f64 = 1_000_000.0;
        if bytes as f64 >= GB {
            format!("{:.1} GB", bytes as f64 / GB)
        } else if bytes as f64 >= MB {
            format!("{:.0} MB", bytes as f64 / MB)
        } else {
            format!("{bytes} B")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMarqueeRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPanelState {
    pub view_mode: LibraryViewMode,
    pub marquee_selection: bool,
    pub active_marquee: Option<LibraryMarqueeRect>,
    pub folders: Vec<LibraryFolderNode>,
    pub active_folder_id: Option<String>,
    pub files: Vec<LibraryFileItem>,
    pub selected_file_ids: Vec<String>,
    pub search_query: String,
    pub storage: StorageUsageMetrics,
    pub resources: MachineResourcesMetrics,
}

impl Default for LibraryPanelState {
    fn default() -> Self {
        Self {
            view_mode: LibraryViewMode::Mosaic,
            marquee_selection: true,
            active_marquee: None,
            folders: Vec::new(),
            active_folder_id: None,
            files: Vec::new(),
            selected_file_ids: Vec::new(),
            search_query: String::new(),
            storage: StorageUsageMetrics::default(),
            resources: MachineResourcesMetrics::default(),
        }
    }
}

impl LibraryPanelState {
    pub fn filtered_files(&self) -> Vec<&LibraryFileItem> {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.files
            .iter()
            .filter(|f| {
                self.active_folder_id
                    .as_deref()
                    .is_none_or(|fid| f.folder_id.as_deref() == Some(fid))
                    && (q.is_empty() || f.name.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn probe_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "views": LibraryViewMode::ALL_STRS,
            "active_view": self.view_mode.as_str(),
            "marquee_selection": self.marquee_selection,
            "storage_used_ratio": self.storage.used_ratio(),
            "folder_count": self.folders.len(),
            "file_count": self.files.len(),
        })
    }
}


/// Provider chart accent colors (`packages/brand/src/tokens*.css`).
pub const PROVIDER_COLOR_CODEX: u32 = 0xd6adf2;
pub const PROVIDER_COLOR_CLAUDE: u32 = 0xd97757;
pub const PROVIDER_COLOR_GROK: u32 = 0x6bc7d9;

/// Resolves a deterministic visual accent color for any real AI provider ID.
#[allow(dead_code)]
pub fn provider_usage_accent_hex(provider_id: &str) -> u32 {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "codex" | "openai" | "openai_responses" => PROVIDER_COLOR_CODEX,
        "claude" | "anthropic" => PROVIDER_COLOR_CLAUDE,
        "grok" | "xai" => PROVIDER_COLOR_GROK,
        "gemini" | "google" | "antigravity" => 0x42a0ff,
        "deepseek" => 0x4f7bff,
        "openrouter" => 0x7c6ff7,
        "qwen" | "dashscope" => 0x7259f0,
        "kimi" | "moonshot" => 0x31cf76,
        "glm" | "zhipu" => 0x3ba6ff,
        "minimax" => 0xf06b8e,
        "mistral" => 0xf08a24,
        "local" | "local_hermes" | "ollama" | "lmstudio" => 0x8c96a4,
        other => {
            const FALLBACKS: [u32; 6] = [
                0x42a0ff, 0x31cf76, 0xf08a24, 0xd6adf2, 0x6bc7d9, 0xd97757,
            ];
            let hash = other
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            FALLBACKS[hash % FALLBACKS.len()]
        }
    }
}

fn is_synthetic_local_usage(provider_id: &str, model: &str) -> bool {
    let p = provider_id.trim().to_ascii_lowercase();
    let m = model.trim().to_ascii_lowercase();
    let tail = m.rsplit_once('/').map(|(_, t)| t).unwrap_or(&m);
    p == "local_hermes" || tail == "hermes-local-v1"
}

fn is_synthetic_local_provider_entry(provider_id: &str, models: &[String], cost_usd: f64) -> bool {
    let p = provider_id.trim().to_ascii_lowercase();
    if p == "local_hermes" {
        return true;
    }
    if p == "local" && (!cost_usd.is_finite() || cost_usd <= 0.0) {
        return models.is_empty()
            || models.iter().all(|m| {
                let t = m.trim().to_ascii_lowercase();
                let tail = t.rsplit_once('/').map(|(_, s)| s).unwrap_or(&t);
                tail.is_empty() || tail == "hermes-local-v1" || tail == "unknown"
            });
    }
    false
}

pub(crate) fn canonicalize_openbot_provider_with_model(raw: &str, model: &str) -> (String, String) {
    let p = raw.trim().to_ascii_lowercase();
    if let Some(rest) = p
        .strip_prefix("magpie_provider:")
        .or_else(|| p.strip_prefix("magpie:"))
    {
        return canonicalize_openbot_provider_with_model(rest, model);
    }
    let base = p.split(':').next().unwrap_or(p.as_str()).trim();
    if base.is_empty()
        || base == "other"
        || base == "unknown"
        || base == "chat_completions"
        || base == "responses"
        || base == "openai_compatible"
    {
        let inferred = infer_provider_from_model(model);
        if inferred != "other" {
            return canonicalize_openbot_provider(inferred);
        }
    }
    canonicalize_openbot_provider(&p)
}

fn canonicalize_openbot_provider(raw: &str) -> (String, String) {
    let p = raw.trim().to_ascii_lowercase();
    if let Some(rest) = p
        .strip_prefix("magpie_provider:")
        .or_else(|| p.strip_prefix("magpie:"))
    {
        return canonicalize_openbot_provider(rest);
    }
    let base = p.split(':').next().unwrap_or(p.as_str());
    match base {
        "codex"
        | "codex_acct"
        | "codex_chatgpt"
        | "codex_oauth"
        | "codex_responses"
        | "magpie_codex"
        | "openai"
        | "openai_responses"
        | "chatgpt" => ("codex".into(), "ChatGPT".into()),
        "claude"
        | "claude_acct"
        | "claude_code"
        | "claude_oauth"
        | "anthropic"
        | "anthropic_messages" => ("claude".into(), "Claude".into()),
        "grok" | "grok_acct" | "grok_supergrok" | "xai" => ("grok".into(), "Grok".into()),
        "gemini"
        | "gemini_acct"
        | "gemini_code_assist"
        | "gemini_generate_content"
        | "magpie_gemini"
        | "google"
        | "google_vertex"
        | "google-vertex"
        | "antigravity"
        | "antigravity_acct" => ("antigravity".into(), "Gemini".into()),
        "opencode" => ("opencode".into(), "OpenCode".into()),
        "cursor" | "cursor_cli" => ("cursor".into(), "Cursor".into()),
        "cline" => ("cline".into(), "Cline".into()),
        "deepseek" => ("deepseek".into(), "DeepSeek".into()),
        "openrouter" => ("openrouter".into(), "OpenRouter".into()),
        "qwen" | "dashscope" => ("qwen".into(), "Qwen".into()),
        "kimi" | "moonshot" => ("kimi".into(), "Kimi".into()),
        "glm" | "zhipu" => ("glm".into(), "GLM".into()),
        "minimax" => ("minimax".into(), "MiniMax".into()),
        "mistral" => ("mistral".into(), "Mistral".into()),
        "copilot" | "github_copilot" => ("copilot".into(), "GitHub Copilot".into()),
        "devin" => ("devin".into(), "Devin".into()),
        "pi" => ("pi".into(), "Pi".into()),
        "muse" => ("muse".into(), "Muse".into()),
        "hermes" | "fabushi" => ("fabushi".into(), "Fabushi".into()),
        "local" | "local_hermes" | "ollama" | "lmstudio" | "vllm" => ("local".into(), "Local".into()),
        "" => ("other".into(), "Other".into()),
        other if other.starts_with("codex_") || other.starts_with("openai_") => {
            ("codex".into(), "ChatGPT".into())
        }
        other if other.starts_with("claude_") || other.starts_with("anthropic_") => {
            ("claude".into(), "Claude".into())
        }
        other
            if other.starts_with("gemini_")
                || other.starts_with("google_")
                || other.starts_with("antigravity_") =>
        {
            ("antigravity".into(), "Gemini".into())
        }
        other if other.starts_with("grok_") || other.starts_with("xai_") => {
            ("grok".into(), "Grok".into())
        }
        other => {
            let mut chars = other.chars();
            let display = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Other".into(),
            };
            (other.to_string(), display)
        }
    }
}

fn reestimate_missing_cost_usd(
    provider_id: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    cache_creation_tokens: u64,
    existing_cost: f64,
) -> f64 {
    if existing_cost.is_finite() && existing_cost > 0.0 {
        return existing_cost;
    }
    if input_tokens == 0 && output_tokens == 0 && cached_tokens == 0 && cache_creation_tokens == 0 {
        return 0.0;
    }
    gpui_telegram_agent::hermes::providers::estimate_token_cost_usd(
        provider_id,
        model,
        gpui_telegram_agent::hermes::providers::ApiMode::ChatCompletions,
        &gpui_telegram_agent::hermes::providers::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens: cached_tokens,
            cache_creation_tokens,
            total_tokens: input_tokens.saturating_add(output_tokens),
            estimated_cost_usd: 0.0,
        },
    )
}

fn openbot_series_color_hex(provider_id: &str, dark_scheme: bool, extra_idx: usize) -> u32 {
    match provider_id {
        "codex" => if dark_scheme { 0xD6ADF2 } else { 0x8E4FC0 },
        "claude" => 0xD97757,
        "grok" => if dark_scheme { 0x6BC7D9 } else { 0x16849B },
        _ => {
            const EXTRAS_DARK: [u32; 4] = [0xD55181, 0x199E70, 0xC98500, 0x3987E5];
            const EXTRAS_LIGHT: [u32; 4] = [0xC4336B, 0x148A61, 0xA86F00, 0x2F74C9];
            if dark_scheme {
                EXTRAS_DARK[extra_idx % EXTRAS_DARK.len()]
            } else {
                EXTRAS_LIGHT[extra_idx % EXTRAS_LIGHT.len()]
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageMetricMode {
    #[default]
    Cost,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageBreakdownTab {
    Models,
    #[default]
    Agents,
    Dates,
    Skills,
}

/// Active header popover / dropdown inside the 1:1 OpenBot `Usage` view (mutually exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageOpenPopover {
    #[default]
    None,
    Machine,
    AgentFilter,
    Metric,
    Period,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelRow {
    pub provider_id: String,
    pub display_provider: String,
    pub model: String,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub cached_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAgentRow {
    pub agent_id: String,
    pub agent_name: String,
    #[serde(default)]
    pub provider_id: String,
    pub sessions_count: u64,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDailyRow {
    pub date: String,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub processed_tokens: u64,
    pub cached_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSkillRow {
    pub skill_name: String,
    pub loads: u64,
    pub cost_usd: f64,
    pub analytics_tokens: u64,
    pub agents_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageSeries {
    pub provider_id: String,
    pub display_name: String,
    pub accent_hex: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub quota_used_ratio: f32,
    pub daily_bars: Vec<f32>,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub has_explicit_quota: bool,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub analytics_tokens: u64,
    #[serde(default)]
    pub daily_cost_usd: Vec<f64>,
    #[serde(default)]
    pub daily_analytics_tokens: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditLedgerEntry {
    pub id: String,
    pub label: String,
    pub delta_credits: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageAndCreditsUiAction {
    SelectRangeDays(u32),
    SelectMetricMode(UsageMetricMode),
    SelectAgentFilter(Option<String>),
    SelectBreakdownTab(UsageBreakdownTab),
    ToggleMachinePopover,
    TogglePopover(UsageOpenPopover),
    ClosePopovers,
    HoverChartBucket(Option<usize>),
    HoverMachineMeter(bool),
    OpenStorage,
    ToggleAboutEstimates,
    Refresh,
    BuyCredits,
    MoveCredits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAndCreditsState {
    pub series: Vec<ProviderUsageSeries>,
    pub wallet_balance_credits: i64,
    pub pending_hold_credits: i64,
    pub selected_range_days: u32,
    pub ledger: Vec<CreditLedgerEntry>,
    #[serde(default)]
    pub date_labels: Vec<String>,
    #[serde(default)]
    pub wallet_ton_balance: f64,
    #[serde(default)]
    pub total_turns: u64,
    #[serde(default)]
    pub is_loading: bool,
    #[serde(default)]
    pub has_synced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
    // 1:1 OpenBot Usage fields
    #[serde(default)]
    pub metric_mode: UsageMetricMode,
    #[serde(default)]
    pub breakdown_tab: UsageBreakdownTab,
    #[serde(default)]
    pub selected_agent_id: Option<String>,
    #[serde(default)]
    pub sessions_count: u64,
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub by_model: Vec<UsageModelRow>,
    #[serde(default)]
    pub by_agent: Vec<UsageAgentRow>,
    #[serde(default)]
    pub daily_rows: Vec<UsageDailyRow>,
    #[serde(default)]
    pub by_skill: Vec<UsageSkillRow>,
    #[serde(default)]
    pub collection_started_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub machine: MachineResourcesMetrics,
    #[serde(default)]
    pub machine_popover_open: bool,
    #[serde(default)]
    pub open_popover: UsageOpenPopover,
    #[serde(default)]
    pub hovered_chart_bucket: Option<usize>,
    #[serde(skip)]
    pub machine_meter_hovered: bool,
    /// Persistent directory of `(agent_id, display_name, provider_id)` so the `All agents` dropdown
    /// stays populated even when filtered to a single assistant.
    #[serde(default)]
    pub available_agents: Vec<(String, String, String)>,
    #[serde(default)]
    pub about_estimates_open: bool,
}

impl Default for UsageAndCreditsState {
    fn default() -> Self {
        Self {
            series: Vec::new(),
            wallet_balance_credits: 0,
            pending_hold_credits: 0,
            selected_range_days: 30,
            ledger: Vec::new(),
            date_labels: Self::local_date_window(30),
            wallet_ton_balance: 0.0,
            total_turns: 0,
            is_loading: false,
            has_synced: false,
            sync_error: None,
            metric_mode: UsageMetricMode::Cost,
            breakdown_tab: UsageBreakdownTab::Agents,
            selected_agent_id: None,
            sessions_count: 0,
            user_messages: 0,
            assistant_messages: 0,
            cache_creation_tokens: 0,
            by_model: Vec::new(),
            by_agent: Vec::new(),
            daily_rows: Vec::new(),
            by_skill: Vec::new(),
            collection_started_at: None,
            updated_at: None,
            machine: MachineResourcesMetrics::default(),
            machine_popover_open: false,
            open_popover: UsageOpenPopover::None,
            hovered_chart_bucket: None,
            machine_meter_hovered: false,
            available_agents: Vec::new(),
            about_estimates_open: false,
        }
    }
}

impl UsageAndCreditsState {
    /// Returns the last `range_days` UTC calendar dates (`YYYY-MM-DD`) ending today inclusive.
    pub fn utc_date_window(range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        let today = Utc::now().date_naive();
        Self::date_window_ending(today, days)
    }

    /// Returns the last `range_days` local OS calendar dates (`YYYY-MM-DD`) ending today inclusive.
    pub fn local_date_window(range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        let today = Local::now().date_naive();
        Self::date_window_ending(today, days)
    }

    fn date_window_ending(end_date: NaiveDate, range_days: u32) -> Vec<String> {
        let days = range_days.clamp(1, 365);
        (0..days)
            .rev()
            .map(|offset| {
                (end_date - ChronoDuration::days(i64::from(offset)))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect()
    }

    /// Updates the directory of known real assistants (`(id, display_name, provider_id)`) so the
    /// agent filter dropdown & breakdown table show crisp real names and provider icons.
    pub fn sync_known_agents(&mut self, agents: Vec<(String, String, String)>) {
        let mut by_id: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (id, name, prov) in &self.available_agents {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                by_id.insert(trimmed.to_string(), (name.clone(), prov.clone()));
            }
        }
        let is_fallback_name = |id: &str, name: &str| -> bool {
            let n = name.trim();
            n.is_empty()
                || n == id
                || n.starts_with("Bot #")
                || n == "New agent"
                || n == "Default Assistant"
        };
        for (id, name, prov) in agents {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                continue;
            }
            let existing = by_id.get(trimmed).cloned();
            let clean_name = if let Some((ref prev_name, _)) = existing {
                if !is_fallback_name(trimmed, prev_name) && is_fallback_name(trimmed, &name) {
                    prev_name.clone()
                } else if name.trim().is_empty() {
                    trimmed.to_string()
                } else {
                    name.trim().to_string()
                }
            } else if name.trim().is_empty() {
                trimmed.to_string()
            } else {
                name.trim().to_string()
            };
            let clean_prov = if prov.trim().is_empty() {
                existing.map(|(_, p)| p).unwrap_or_default()
            } else {
                canonicalize_openbot_provider(&prov).0
            };
            by_id.insert(trimmed.to_string(), (clean_name, clean_prov));
        }
        self.available_agents = by_id
            .into_iter()
            .map(|(id, (name, prov))| (id, name, prov))
            .collect();
        self.enrich_agent_rows_from_directory();
    }

    fn enrich_agent_rows_from_directory(&mut self) {
        if self.available_agents.is_empty() || self.by_agent.is_empty() {
            return;
        }
        let lookup: HashMap<&str, (&str, &str)> = self
            .available_agents
            .iter()
            .map(|(id, name, prov)| (id.as_str(), (name.as_str(), prov.as_str())))
            .collect();
        for row in &mut self.by_agent {
            if let Some(&(known_name, known_prov)) = lookup.get(row.agent_id.as_str()) {
                if !known_name.is_empty()
                    && (row.agent_name == row.agent_id
                        || row.agent_name.starts_with("Bot #")
                        || row.agent_name == "New agent"
                        || row.agent_name == "Default Assistant")
                {
                    row.agent_name = known_name.to_string();
                }
                if row.provider_id.is_empty() && !known_prov.is_empty() {
                    row.provider_id = known_prov.to_string();
                }
            }
        }
    }

    /// Returns `true` when at least one real turn, message, or token exists in the selected period.
    pub fn has_real_usage(&self) -> bool {
        self.total_turns > 0
            || self.user_messages > 0
            || self.assistant_messages > 0
            || self.total_tokens() > 0
            || self.total_cost_usd() > 0.0
    }

    /// Total processed tokens including cache reads (`input + output`).
    pub fn total_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.input_tokens.saturating_add(s.output_tokens))
            .fold(0u64, u64::saturating_add)
    }

    /// OpenBot's headline `analyticsTokens` (`max(0, processedTokens - cachedInput)` — excludes cache reads).
    pub fn total_analytics_tokens(&self) -> u64 {
        self.total_tokens().saturating_sub(self.total_cached_tokens())
    }

    pub fn total_cached_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.cached_tokens)
            .fold(0u64, u64::saturating_add)
    }

    pub fn total_cache_creation_tokens(&self) -> u64 {
        let from_series: u64 = self
            .series
            .iter()
            .map(|s| s.cache_creation_tokens)
            .fold(0u64, u64::saturating_add);
        from_series.max(self.cache_creation_tokens)
    }

    pub fn total_output_tokens(&self) -> u64 {
        self.series
            .iter()
            .map(|s| s.output_tokens)
            .fold(0u64, u64::saturating_add)
    }

    pub fn total_uncached_input_tokens(&self) -> u64 {
        let total_in: u64 = self
            .series
            .iter()
            .map(|s| s.input_tokens)
            .fold(0u64, u64::saturating_add);
        total_in
            .saturating_sub(self.total_cached_tokens())
            .saturating_sub(self.total_cache_creation_tokens())
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.series
            .iter()
            .map(|s| {
                if s.cost_usd.is_finite() {
                    s.cost_usd.max(0.0)
                } else {
                    0.0
                }
            })
            .sum()
    }

    /// Formats a USD figure into individual rolling-drum characters (kept for backward compatibility).
    pub fn format_rolling_price_digits(usd: f64) -> Vec<char> {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        format!("${:.2}", safe).chars().collect()
    }

    /// Formats a real USD cost without hiding small positive sub-cent API spend.
    pub fn format_cost_usd(usd: f64) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        if safe > 0.0 && safe < 0.01 {
            format!("${:.4}", safe)
        } else {
            format!("${:.2}", safe)
        }
    }

    /// OpenBot localized USD formatting (`US$0.43`, `US$0.0039` in zh-CN; `$0.43`, `$0.0039` in en).
    pub fn format_usd_openbot(usd: f64, is_zh: bool) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        let prefix = if is_zh { "US$" } else { "$" };
        if safe > 0.0 && safe < 0.01 {
            let digits = ((-safe.log10().floor() as isize) + 1).clamp(2, 6) as usize;
            let raw = format!("{safe:.digits$}");
            let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
            format!("{prefix}{trimmed}")
        } else {
            format!("{prefix}{:.2}", safe)
        }
    }

    /// OpenBot axis USD formatting (compact above $1,000, matching `usageAxisCost`).
    pub fn format_axis_usd_openbot(usd: f64, is_zh: bool) -> String {
        let safe = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
        let prefix = if is_zh { "US$" } else { "$" };
        if safe >= 1_000.0 {
            if is_zh && safe >= 10_000.0 {
                format!("{prefix}{:.1}万", safe / 10_000.0)
            } else {
                format!("{prefix}{:.1}K", safe / 1_000.0)
            }
        } else {
            Self::format_usd_openbot(safe, is_zh)
        }
    }

    /// OpenBot exact USD table cell (`0.4215 USD`, matching `usageExactCost`).
    pub fn format_exact_usd_openbot(usd: f64, is_zh: bool) -> String {
        if !usd.is_finite() || usd < 0.0 {
            return if is_zh { "无费用估算" } else { "No cost estimate" }.to_string();
        }
        if usd == 0.0 {
            return "0 USD".to_string();
        }
        let raw = format!("{usd:.6}");
        let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} USD")
    }

    /// Formats a token count with thousands separators for exact table display.
    pub fn format_token_count(tokens: u64) -> String {
        let s = tokens.to_string();
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len() + s.len() / 3);
        for (idx, &b) in bytes.iter().enumerate() {
            if idx > 0 && (bytes.len() - idx) % 3 == 0 {
                out.push(',');
            }
            out.push(b as char);
        }
        out
    }

    /// OpenBot compact localized token count (`20.83万`, `1866` in zh; `208.3K`, `1.87K` in en).
    pub fn format_compact_tokens(tokens: u64, is_zh: bool) -> String {
        let trim_2dp = |v: f64| -> String {
            let s = format!("{v:.2}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        if is_zh {
            if tokens >= 100_000_000 {
                format!("{}亿", trim_2dp(tokens as f64 / 100_000_000.0))
            } else if tokens >= 10_000 {
                format!("{:.2}万", tokens as f64 / 10_000.0)
            } else {
                tokens.to_string()
            }
        } else if tokens >= 1_000_000_000 {
            format!("{}B", trim_2dp(tokens as f64 / 1_000_000_000.0))
        } else if tokens >= 1_000_000 {
            format!("{}M", trim_2dp(tokens as f64 / 1_000_000.0))
        } else if tokens >= 1_000 {
            format!("{:.1}K", tokens as f64 / 1_000.0)
        } else {
            tokens.to_string()
        }
    }

    /// Resets usage and credits state back to clean empty zero values (used on logout / account switch).
    pub fn reset(&mut self) {
        let range = self.selected_range_days.clamp(1, 365);
        let machine = self.machine;
        *self = Self {
            selected_range_days: range,
            date_labels: Self::local_date_window(range),
            machine,
            ..Self::default()
        };
    }

    /// Updates live host CPU, memory, and disk telemetry sampled from the OS.
    pub fn apply_machine_metrics(&mut self, metrics: MachineResourcesMetrics) {
        self.machine = metrics;
    }

    /// Applies real server wallet balance and transaction ledger entries.
    pub fn apply_wallet(
        &mut self,
        stars_balance: i64,
        ton_balance: f64,
        pending_hold: i64,
        ledger: Vec<CreditLedgerEntry>,
    ) {
        self.wallet_balance_credits = stars_balance.max(0);
        self.wallet_ton_balance = if ton_balance.is_finite() {
            ton_balance.max(0.0)
        } else {
            0.0
        };
        self.pending_hold_credits = pending_hold.max(0);
        self.ledger = ledger;
    }

    /// Recomputes usage analytics strictly from real Hermes server telemetry and/or real local
    /// OpenBot SQLite `AgentUsageStore` host analytics.
    pub fn apply_live_sources(
        &mut self,
        hermes: Option<&HermesUsageSummaryDto>,
        openbot: Option<&HostAnalytics>,
        range_days: u32,
    ) {
        self.apply_live_sources_with_local_fabushi(hermes, None, openbot, range_days);
    }

    /// Recomputes full 1:1 OpenBot usage report from all real telemetry sources:
    /// 1) Remote/local Hermes server `GET /api/v1/hermes/usage`
    /// 2) Local in-process `FabushiBotHost` SQLite `usage_events` (across ALL bot DBs)
    /// 3) Local `openbot.db` `AgentUsageStore` host analytics
    ///
    /// Strictly strips synthetic offline rule-bot (`local_hermes` / `hermes-local-v1`) artifacts
    /// even when connected to an older backend build.
    pub fn apply_live_sources_with_local_fabushi(
        &mut self,
        server_hermes: Option<&HermesUsageSummaryDto>,
        local_fabushi_hermes: Option<&HermesUsageSummaryDto>,
        openbot: Option<&HostAnalytics>,
        range_days: u32,
    ) {
        let clamped_days = range_days.clamp(1, 365);
        self.selected_range_days = clamped_days;

        // Anchor the date window to the latest calendar date across real local/remote inputs so
        // both local-timezone hosts (e.g. UTC+8) and UTC test fixtures align cleanly without drift.
        let mut end_date = Local::now().date_naive();
        for src in [server_hermes, local_fabushi_hermes].into_iter().flatten() {
            if let Some(last) = src.dates.last() {
                if let Ok(d) = NaiveDate::parse_from_str(last.trim(), "%Y-%m-%d") {
                    if d > end_date {
                        end_date = d;
                    }
                }
            }
            for day in &src.daily {
                if let Ok(d) = NaiveDate::parse_from_str(day.date.trim(), "%Y-%m-%d") {
                    if d > end_date {
                        end_date = d;
                    }
                }
            }
        }
        if let Some(ob) = openbot {
            if let Ok(d) = NaiveDate::parse_from_str(ob.end_date.trim(), "%Y-%m-%d") {
                if d > end_date {
                    end_date = d;
                }
            }
        }

        let dates: Vec<String> = Self::date_window_ending(end_date, clamped_days);
        let date_index: HashMap<&str, usize> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| (d.as_str(), i))
            .collect();

        struct Acc {
            provider_id: String,
            display_name: String,
            input_tokens: u64,
            output_tokens: u64,
            cached_tokens: u64,
            cache_creation_tokens: u64,
            cost_usd: f64,
            turns: u64,
            daily_cost: Vec<f64>,
            daily_tokens: Vec<u64>,
            daily_cached: Vec<u64>,
            models: BTreeSet<String>,
        }

        let mut merged: BTreeMap<String, Acc> = BTreeMap::new();
        let mut model_map: BTreeMap<(String, String), UsageModelRow> = BTreeMap::new();
        let mut agent_map: BTreeMap<String, UsageAgentRow> = BTreeMap::new();
        let mut daily_map: BTreeMap<String, UsageDailyRow> = BTreeMap::new();
        let mut skill_map: BTreeMap<String, UsageSkillRow> = BTreeMap::new();

        let mut total_turns: u64 = 0;
        let mut sessions_count: u64 = 0;
        let mut user_messages: u64 = 0;
        let mut assistant_messages: u64 = 0;
        let mut total_cache_creation: u64 = 0;
        let mut earliest_start: Option<String> = None;

        let mut absorb_hermes = |h: &HermesUsageSummaryDto| {
            let mut source_had_real_usage = false;
            let mut source_real_turns: u64 = 0;
            let mut source_synthetic_only = false;

            if !h.by_provider.is_empty() {
                let mut kept_any = false;
                for p in &h.by_provider {
                    if is_synthetic_local_provider_entry(&p.provider_id, &p.models, p.cost_usd) {
                        continue;
                    }
                    kept_any = true;
                    source_had_real_usage = true;
                    source_real_turns = source_real_turns.saturating_add(p.turns);

                    let first_model = p.models.first().map(String::as_str).unwrap_or("");
                    let (pid, default_name) =
                        canonicalize_openbot_provider_with_model(&p.provider_id, first_model);
                    let raw_disp = p.display_name.trim();
                    let raw_disp_is_internal = raw_disp.is_empty()
                        || raw_disp.contains(':')
                        || raw_disp.contains('@')
                        || raw_disp == "OpenAI / Codex"
                        || raw_disp.eq_ignore_ascii_case("google_vertex")
                        || raw_disp.eq_ignore_ascii_case("google-vertex")
                        || raw_disp.eq_ignore_ascii_case("codex")
                        || raw_disp.starts_with("magpie_");
                    let is_known_canonical = matches!(
                        pid.as_str(),
                        "codex"
                            | "claude"
                            | "grok"
                            | "antigravity"
                            | "opencode"
                            | "cursor"
                            | "cline"
                            | "deepseek"
                            | "openrouter"
                            | "qwen"
                            | "kimi"
                            | "glm"
                            | "minimax"
                            | "mistral"
                            | "copilot"
                            | "devin"
                            | "pi"
                            | "muse"
                            | "hermes"
                            | "local"
                    );
                    let display_name = if is_known_canonical || raw_disp_is_internal {
                        default_name
                    } else {
                        raw_disp.to_string()
                    };
                    let effective_cost = reestimate_missing_cost_usd(
                        &pid,
                        first_model,
                        p.input_tokens,
                        p.output_tokens,
                        p.cached_tokens,
                        p.cache_creation_tokens,
                        p.cost_usd,
                    );
                    let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                        provider_id: pid.clone(),
                        display_name,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        cache_creation_tokens: 0,
                        cost_usd: 0.0,
                        turns: 0,
                        daily_cost: vec![0.0; dates.len()],
                        daily_tokens: vec![0; dates.len()],
                        daily_cached: vec![0; dates.len()],
                        models: BTreeSet::new(),
                    });
                    entry.input_tokens = entry.input_tokens.saturating_add(p.input_tokens);
                    entry.output_tokens = entry.output_tokens.saturating_add(p.output_tokens);
                    entry.cached_tokens = entry.cached_tokens.saturating_add(p.cached_tokens);
                    entry.cache_creation_tokens = entry
                        .cache_creation_tokens
                        .saturating_add(p.cache_creation_tokens);
                    if effective_cost.is_finite() && effective_cost > 0.0 {
                        entry.cost_usd += effective_cost;
                    }
                    entry.turns = entry.turns.saturating_add(p.turns);
                    for m in &p.models {
                        if !m.trim().is_empty() && !is_synthetic_local_usage(&pid, m) {
                            entry.models.insert(m.trim().to_string());
                        }
                    }
                    let mut daily_cost_sum = 0.0_f64;
                    let mut daily_tok_sum = 0u64;
                    for (src_idx, d_str) in h.dates.iter().enumerate() {
                        if let Some(&dst_idx) = date_index.get(d_str.as_str()) {
                            let c = p.daily_cost_usd.get(src_idx).copied().unwrap_or(0.0);
                            let t = p.daily_tokens.get(src_idx).copied().unwrap_or(0);
                            let cache_d = p.daily_cached_tokens.get(src_idx).copied().unwrap_or(0);
                            if c.is_finite() && c > 0.0 {
                                entry.daily_cost[dst_idx] += c;
                                daily_cost_sum += c;
                            }
                            entry.daily_tokens[dst_idx] =
                                entry.daily_tokens[dst_idx].saturating_add(t);
                            entry.daily_cached[dst_idx] =
                                entry.daily_cached[dst_idx].saturating_add(cache_d);
                            daily_tok_sum = daily_tok_sum.saturating_add(t);
                        }
                    }
                    // If server reported daily tokens but zero daily cost for a newly priced model,
                    // distribute the re-estimated cost proportionally across days with token activity.
                    if daily_cost_sum <= 0.0 && effective_cost > 0.0 && daily_tok_sum > 0 {
                        for (src_idx, d_str) in h.dates.iter().enumerate() {
                            if let Some(&dst_idx) = date_index.get(d_str.as_str()) {
                                let t = p.daily_tokens.get(src_idx).copied().unwrap_or(0);
                                if t > 0 {
                                    entry.daily_cost[dst_idx] +=
                                        effective_cost * (t as f64 / daily_tok_sum as f64);
                                }
                            }
                        }
                    }
                }
                if !kept_any {
                    source_synthetic_only = true;
                }
            } else if h.prompt_tokens > 0 || h.completion_tokens > 0 || h.estimated_cost_usd > 0.0 {
                if !h.by_model.is_empty() {
                    let mut kept_any = false;
                    for row in &h.by_model {
                        let model = row.get("model").and_then(|v| v.as_str()).unwrap_or("unknown");
                        let raw_p = row
                            .get("provider_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_else(|| infer_provider_from_model(model));
                        if is_synthetic_local_usage(raw_p, model) {
                            continue;
                        }
                        let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache_cr = row
                            .get("cache_creation_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let raw_cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        if is_synthetic_local_provider_entry(raw_p, &[model.to_string()], raw_cost) {
                            continue;
                        }
                        kept_any = true;
                        source_had_real_usage = true;
                        let cost = reestimate_missing_cost_usd(
                            raw_p, model, in_t, out_t, cache_t, cache_cr, raw_cost,
                        );
                        let turns = row.get("message_count").and_then(|v| v.as_u64()).unwrap_or(0);
                        source_real_turns = source_real_turns.saturating_add(turns);
                        let (pid, display_name) = canonicalize_openbot_provider(raw_p);
                        let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                            provider_id: pid,
                            display_name,
                            input_tokens: 0,
                            output_tokens: 0,
                            cached_tokens: 0,
                            cache_creation_tokens: 0,
                            cost_usd: 0.0,
                            turns: 0,
                            daily_cost: vec![0.0; dates.len()],
                            daily_tokens: vec![0; dates.len()],
                            daily_cached: vec![0; dates.len()],
                            models: BTreeSet::new(),
                        });
                        entry.input_tokens = entry.input_tokens.saturating_add(in_t);
                        entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                        entry.cached_tokens = entry.cached_tokens.saturating_add(cache_t);
                        entry.cache_creation_tokens =
                            entry.cache_creation_tokens.saturating_add(cache_cr);
                        if cost.is_finite() && cost > 0.0 {
                            entry.cost_usd += cost;
                        }
                        entry.turns = entry.turns.saturating_add(turns);
                        entry.models.insert(model.to_string());
                        if let Some(last) = entry.daily_cost.last_mut() {
                            if cost.is_finite() && cost > 0.0 {
                                *last += cost;
                            }
                        }
                        if let Some(last) = entry.daily_tokens.last_mut() {
                            *last = last.saturating_add(in_t.saturating_add(out_t));
                        }
                        if let Some(last) = entry.daily_cached.last_mut() {
                            *last = last.saturating_add(cache_t);
                        }
                    }
                    if !kept_any {
                        source_synthetic_only = true;
                    }
                } else if h.estimated_cost_usd > 0.0 {
                    source_had_real_usage = true;
                    source_real_turns = h.total_turns;
                    let entry = merged.entry("other".to_string()).or_insert_with(|| Acc {
                        provider_id: "other".to_string(),
                        display_name: "AI Usage".to_string(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_tokens: 0,
                        cache_creation_tokens: 0,
                        cost_usd: 0.0,
                        turns: 0,
                        daily_cost: vec![0.0; dates.len()],
                        daily_tokens: vec![0; dates.len()],
                        daily_cached: vec![0; dates.len()],
                        models: BTreeSet::new(),
                    });
                    entry.input_tokens = entry.input_tokens.saturating_add(h.prompt_tokens);
                    entry.output_tokens = entry.output_tokens.saturating_add(h.completion_tokens);
                    entry.cached_tokens = entry.cached_tokens.saturating_add(h.cached_tokens);
                    entry.cost_usd += h.estimated_cost_usd;
                    entry.turns = entry.turns.saturating_add(h.total_turns);
                    if let Some(last) = entry.daily_cost.last_mut() {
                        *last += h.estimated_cost_usd;
                    }
                    if let Some(last) = entry.daily_tokens.last_mut() {
                        *last = last.saturating_add(h.prompt_tokens.saturating_add(h.completion_tokens));
                    }
                    if let Some(last) = entry.daily_cached.last_mut() {
                        *last = last.saturating_add(h.cached_tokens);
                    }
                } else {
                    source_synthetic_only = true;
                }
            }

            if source_synthetic_only || !source_had_real_usage {
                return;
            }

            let effective_turns = if source_real_turns > 0 {
                source_real_turns
            } else {
                h.total_turns
            };
            total_turns = total_turns.saturating_add(effective_turns);
            sessions_count = sessions_count.saturating_add(h.sessions_count);
            user_messages = user_messages.saturating_add(if h.user_messages > 0 {
                h.user_messages
            } else {
                effective_turns
            });
            assistant_messages = assistant_messages.saturating_add(if h.assistant_messages > 0 {
                h.assistant_messages
            } else {
                effective_turns
            });
            total_cache_creation = total_cache_creation.saturating_add(h.cache_creation_tokens);
            if let Some(ref s) = h.collection_started_at {
                if !s.trim().is_empty()
                    && earliest_start
                        .as_deref()
                        .is_none_or(|prev| s.as_str() < prev)
                {
                    earliest_start = Some(s.clone());
                }
            }

            // Breakdown: Models
            for row in &h.by_model {
                let model = row
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .trim();
                if model.is_empty() {
                    continue;
                }
                let raw_p = row
                    .get("provider_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| infer_provider_from_model(model));
                if is_synthetic_local_usage(raw_p, model) {
                    continue;
                }
                let in_t = row.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let out_t = row.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_t = row.get("cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_cr = row
                    .get("cache_creation_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let raw_cost = row.get("total_cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if is_synthetic_local_provider_entry(raw_p, &[model.to_string()], raw_cost) {
                    continue;
                }
                let cost = reestimate_missing_cost_usd(
                    raw_p, model, in_t, out_t, cache_t, cache_cr, raw_cost,
                );
                let (pid, display_provider) =
                    canonicalize_openbot_provider_with_model(raw_p, model);
                let turns = row.get("message_count").and_then(|v| v.as_u64()).unwrap_or(0);
                let proc_t = in_t.saturating_add(out_t);
                let ana_t = proc_t.saturating_sub(cache_t);
                let uncached_in = in_t.saturating_sub(cache_t).saturating_sub(cache_cr);

                let m_entry = model_map
                    .entry((pid.clone(), model.to_string()))
                    .or_insert_with(|| UsageModelRow {
                        provider_id: pid,
                        display_provider,
                        model: model.to_string(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if cost.is_finite() && cost > 0.0 {
                    m_entry.cost_usd += cost;
                }
                m_entry.analytics_tokens = m_entry.analytics_tokens.saturating_add(ana_t);
                m_entry.processed_tokens = m_entry.processed_tokens.saturating_add(proc_t);
                m_entry.cached_tokens = m_entry.cached_tokens.saturating_add(cache_t);
                m_entry.uncached_input_tokens =
                    m_entry.uncached_input_tokens.saturating_add(uncached_in);
                m_entry.cache_creation_tokens =
                    m_entry.cache_creation_tokens.saturating_add(cache_cr);
                m_entry.output_tokens = m_entry.output_tokens.saturating_add(out_t);
                m_entry.turns = m_entry.turns.saturating_add(turns);
            }

            // Breakdown: Agents
            for a in &h.by_agent {
                if is_synthetic_local_provider_entry(&a.provider_id, &[], a.cost_usd) {
                    continue;
                }
                let proc_t = a.input_tokens.saturating_add(a.output_tokens);
                let ana_t = proc_t.saturating_sub(a.cached_tokens);
                let canonical_pid = if a.provider_id.trim().is_empty() {
                    String::new()
                } else {
                    canonicalize_openbot_provider(&a.provider_id).0
                };
                let entry = agent_map
                    .entry(a.agent_id.clone())
                    .or_insert_with(|| UsageAgentRow {
                        agent_id: a.agent_id.clone(),
                        agent_name: a.agent_name.clone(),
                        provider_id: canonical_pid.clone(),
                        sessions_count: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        turns: 0,
                    });
                if entry.provider_id.is_empty() && !canonical_pid.is_empty() {
                    entry.provider_id = canonical_pid;
                }
                entry.sessions_count = entry.sessions_count.saturating_add(a.sessions);
                if a.cost_usd.is_finite() && a.cost_usd > 0.0 {
                    entry.cost_usd += a.cost_usd;
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.turns = entry.turns.saturating_add(a.turns);
            }

            // Breakdown: Daily
            for d in &h.daily {
                let proc_t = if d.processed_tokens > 0 {
                    d.processed_tokens
                } else {
                    d.uncached_input
                        .saturating_add(d.cached_input)
                        .saturating_add(d.cache_creation)
                        .saturating_add(d.output)
                };
                if proc_t == 0 && d.cost_usd <= 0.0 && d.turns == 0 {
                    continue;
                }
                let ana_t = proc_t.saturating_sub(d.cached_input);
                let entry = daily_map
                    .entry(d.date.clone())
                    .or_insert_with(|| UsageDailyRow {
                        date: d.date.clone(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if d.cost_usd.is_finite() && d.cost_usd > 0.0 {
                    entry.cost_usd += d.cost_usd;
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(d.cached_input);
                entry.uncached_input_tokens =
                    entry.uncached_input_tokens.saturating_add(d.uncached_input);
                entry.cache_creation_tokens = entry
                    .cache_creation_tokens
                    .saturating_add(d.cache_creation);
                entry.output_tokens = entry.output_tokens.saturating_add(d.output);
                entry.turns = entry.turns.saturating_add(d.turns);
            }

            // Breakdown: Skills
            for sk in &h.by_skill {
                let row = skill_map
                    .entry(sk.skill.clone())
                    .or_insert_with(|| UsageSkillRow {
                        skill_name: sk.skill.clone(),
                        loads: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        agents_count: 0,
                    });
                row.loads = row.loads.saturating_add(sk.loads);
                if sk.cost_usd.is_finite() && sk.cost_usd > 0.0 {
                    row.cost_usd += sk.cost_usd;
                }
                row.analytics_tokens = row.analytics_tokens.saturating_add(sk.tokens);
                row.agents_count = row.agents_count.max(sk.agents);
            }
        };

        if let Some(h) = server_hermes {
            absorb_hermes(h);
        }
        if let Some(lf) = local_fabushi_hermes {
            absorb_hermes(lf);
        }

        if let Some(ob) = openbot {
            let ob_has_activity = ob.totals.turns > 0
                || ob.totals.user_messages > 0
                || ob.totals.processed_tokens > 0
                || ob.totals.estimated_cost_usd.unwrap_or(0.0) > 0.0;
            if ob_has_activity {
                total_turns = total_turns.saturating_add(ob.totals.turns as u64);
                sessions_count = sessions_count.saturating_add(ob.totals.sessions as u64);
                user_messages = user_messages.saturating_add(ob.totals.user_messages as u64);
                assistant_messages = assistant_messages.saturating_add(if ob.totals.assistant_messages > 0 {
                    ob.totals.assistant_messages as u64
                } else {
                    ob.totals.turns as u64
                });
                total_cache_creation =
                    total_cache_creation.saturating_add(ob.totals.cache_creation.unwrap_or(0));
            }
            if !ob.collection_started_at.trim().is_empty()
                && earliest_start
                    .as_deref()
                    .is_none_or(|prev| ob.collection_started_at.as_str() < prev)
            {
                earliest_start = Some(ob.collection_started_at.clone());
            }

            for m in &ob.models {
                if is_synthetic_local_usage(&m.provider, &m.model) {
                    continue;
                }
                let (pid, display_name) = canonicalize_openbot_provider(&m.provider);
                let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                    provider_id: pid.clone(),
                    display_name: display_name.clone(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    turns: 0,
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                    models: BTreeSet::new(),
                });
                let uncached = m.totals.uncached_input.unwrap_or(0);
                let cached = m.totals.cached_input.unwrap_or(0);
                let cache_cr = m.totals.cache_creation.unwrap_or(0);
                let in_t = uncached.saturating_add(cached).saturating_add(cache_cr);
                let out_t = m.totals.output.unwrap_or(0);
                let cost = reestimate_missing_cost_usd(
                    &pid,
                    &m.model,
                    in_t,
                    out_t,
                    cached,
                    cache_cr,
                    m.totals.estimated_cost_usd.unwrap_or(0.0),
                );
                entry.input_tokens = entry.input_tokens.saturating_add(in_t);
                entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(cached);
                entry.cache_creation_tokens = entry.cache_creation_tokens.saturating_add(cache_cr);
                if cost.is_finite() && cost > 0.0 {
                    entry.cost_usd += cost;
                }
                entry.turns = entry.turns.saturating_add(m.totals.turns as u64);
                if !m.model.trim().is_empty() {
                    entry.models.insert(m.model.trim().to_string());
                    let proc_t = in_t.saturating_add(out_t);
                    let ana_t = proc_t.saturating_sub(cached);
                    let m_row = model_map
                        .entry((pid.clone(), m.model.trim().to_string()))
                        .or_insert_with(|| UsageModelRow {
                            provider_id: pid,
                            display_provider: display_name,
                            model: m.model.trim().to_string(),
                            cost_usd: 0.0,
                            analytics_tokens: 0,
                            processed_tokens: 0,
                            cached_tokens: 0,
                            uncached_input_tokens: 0,
                            cache_creation_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        });
                    if cost.is_finite() && cost > 0.0 {
                        m_row.cost_usd += cost;
                    }
                    m_row.analytics_tokens = m_row.analytics_tokens.saturating_add(ana_t);
                    m_row.processed_tokens = m_row.processed_tokens.saturating_add(proc_t);
                    m_row.cached_tokens = m_row.cached_tokens.saturating_add(cached);
                    m_row.uncached_input_tokens =
                        m_row.uncached_input_tokens.saturating_add(uncached);
                    m_row.cache_creation_tokens =
                        m_row.cache_creation_tokens.saturating_add(cache_cr);
                    m_row.output_tokens = m_row.output_tokens.saturating_add(out_t);
                    m_row.turns = m_row.turns.saturating_add(m.totals.turns as u64);
                }
            }
            for pd in &ob.provider_daily {
                if is_synthetic_local_usage(&pd.provider, "") {
                    continue;
                }
                let (pid, display_name) = canonicalize_openbot_provider(&pd.provider);
                let entry = merged.entry(pid.clone()).or_insert_with(|| Acc {
                    provider_id: pid,
                    display_name,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    turns: 0,
                    daily_cost: vec![0.0; dates.len()],
                    daily_tokens: vec![0; dates.len()],
                    daily_cached: vec![0; dates.len()],
                    models: BTreeSet::new(),
                });
                if let Some(&idx) = date_index.get(pd.date.as_str()) {
                    if let Some(c) = pd.estimated_cost_usd {
                        if c.is_finite() && c > 0.0 {
                            entry.daily_cost[idx] += c;
                        }
                    }
                    entry.daily_tokens[idx] =
                        entry.daily_tokens[idx].saturating_add(pd.processed_tokens);
                    entry.daily_cached[idx] = entry.daily_cached[idx]
                        .saturating_add(pd.cached_input.unwrap_or(0));
                }
            }
            for a in &ob.agents {
                let proc_t = a.totals.processed_tokens;
                let cached = a.totals.cached_input.unwrap_or(0);
                let ana_t = proc_t.saturating_sub(cached);
                let entry = agent_map
                    .entry(a.agent_id.clone())
                    .or_insert_with(|| UsageAgentRow {
                        agent_id: a.agent_id.clone(),
                        agent_name: if a.agent_id == WORKFLOWS_USAGE_ID {
                            "Workflows".to_string()
                        } else {
                            a.agent_id.clone()
                        },
                        provider_id: String::new(),
                        sessions_count: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        turns: 0,
                    });
                entry.sessions_count = entry.sessions_count.saturating_add(a.totals.sessions as u64);
                if let Some(c) = a.totals.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        entry.cost_usd += c;
                    }
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.turns = entry.turns.saturating_add(a.totals.turns as u64);
            }
            for d in &ob.daily {
                let proc_t = d.totals.processed_tokens;
                let cached = d.totals.cached_input.unwrap_or(0);
                let cache_cr = d.totals.cache_creation.unwrap_or(0);
                let uncached = d.totals.uncached_input.unwrap_or(0);
                let out_t = d.totals.output.unwrap_or(0);
                if proc_t == 0 && d.totals.estimated_cost_usd.unwrap_or(0.0) <= 0.0 && d.totals.turns == 0 {
                    continue;
                }
                let ana_t = proc_t.saturating_sub(cached);
                let entry = daily_map
                    .entry(d.date.clone())
                    .or_insert_with(|| UsageDailyRow {
                        date: d.date.clone(),
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        processed_tokens: 0,
                        cached_tokens: 0,
                        uncached_input_tokens: 0,
                        cache_creation_tokens: 0,
                        output_tokens: 0,
                        turns: 0,
                    });
                if let Some(c) = d.totals.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        entry.cost_usd += c;
                    }
                }
                entry.analytics_tokens = entry.analytics_tokens.saturating_add(ana_t);
                entry.processed_tokens = entry.processed_tokens.saturating_add(proc_t);
                entry.cached_tokens = entry.cached_tokens.saturating_add(cached);
                entry.uncached_input_tokens = entry.uncached_input_tokens.saturating_add(uncached);
                entry.cache_creation_tokens = entry.cache_creation_tokens.saturating_add(cache_cr);
                entry.output_tokens = entry.output_tokens.saturating_add(out_t);
                entry.turns = entry.turns.saturating_add(d.totals.turns as u64);
            }
            for sk in &ob.skills {
                let row = skill_map
                    .entry(sk.skill.clone())
                    .or_insert_with(|| UsageSkillRow {
                        skill_name: sk.skill.clone(),
                        loads: 0,
                        cost_usd: 0.0,
                        analytics_tokens: 0,
                        agents_count: 0,
                    });
                row.loads = row.loads.saturating_add(sk.loads as u64);
                if let Some(c) = sk.estimated_cost_usd {
                    if c.is_finite() && c > 0.0 {
                        row.cost_usd += c;
                    }
                }
                row.analytics_tokens = row.analytics_tokens.saturating_add(sk.tokens);
                row.agents_count = row.agents_count.max(sk.agents as u64);
            }
        }

        let mut accs: Vec<Acc> = merged
            .into_values()
            .filter(|a| a.input_tokens > 0 || a.output_tokens > 0 || a.cost_usd > 0.0)
            .collect();
        accs.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens))
                })
                .then_with(|| a.provider_id.cmp(&b.provider_id))
        });

        let total_cost: f64 = accs.iter().map(|a| a.cost_usd).sum();
        let total_ana_tok: u64 = accs
            .iter()
            .map(|a| a.input_tokens.saturating_add(a.output_tokens).saturating_sub(a.cached_tokens))
            .sum();

        let max_daily_cost = accs
            .iter()
            .flat_map(|a| a.daily_cost.iter().copied())
            .fold(0.0_f64, f64::max);
        let max_daily_ana = accs
            .iter()
            .flat_map(|a| {
                a.daily_tokens
                    .iter()
                    .zip(a.daily_cached.iter())
                    .map(|(&t, &c)| t.saturating_sub(c))
            })
            .max()
            .unwrap_or(0);

        // Synthesize daily rows from merged series if sources didn't populate daily_map directly.
        if daily_map.is_empty() && !accs.is_empty() {
            for (d_idx, d_str) in dates.iter().enumerate() {
                let mut d_cost = 0.0;
                let mut d_proc = 0u64;
                let mut d_cached = 0u64;
                for a in &accs {
                    d_cost += a.daily_cost.get(d_idx).copied().unwrap_or(0.0);
                    d_proc = d_proc.saturating_add(a.daily_tokens.get(d_idx).copied().unwrap_or(0));
                    d_cached = d_cached.saturating_add(a.daily_cached.get(d_idx).copied().unwrap_or(0));
                }
                if d_cost > 0.0 || d_proc > 0 {
                    daily_map.insert(
                        d_str.clone(),
                        UsageDailyRow {
                            date: d_str.clone(),
                            cost_usd: d_cost,
                            analytics_tokens: d_proc.saturating_sub(d_cached),
                            processed_tokens: d_proc,
                            cached_tokens: d_cached,
                            uncached_input_tokens: 0,
                            cache_creation_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        },
                    );
                }
            }
        }

        let mut extra_color_idx = 0usize;
        self.series = accs
            .into_iter()
            .map(|a| {
                let prov_proc = a.input_tokens.saturating_add(a.output_tokens);
                let prov_ana = prov_proc.saturating_sub(a.cached_tokens);
                let share = if total_cost > 0.0 {
                    (a.cost_usd / total_cost) as f32
                } else if total_ana_tok > 0 {
                    (prov_ana as f64 / total_ana_tok as f64) as f32
                } else {
                    0.0
                };
                let daily_analytics: Vec<u64> = a
                    .daily_tokens
                    .iter()
                    .zip(a.daily_cached.iter())
                    .map(|(&t, &c)| t.saturating_sub(c))
                    .collect();
                let daily_bars: Vec<f32> = if max_daily_cost > 0.0 {
                    a.daily_cost
                        .iter()
                        .map(|&c| {
                            if c > 0.0 {
                                (c / max_daily_cost).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            }
                        })
                        .collect()
                } else if max_daily_ana > 0 {
                    daily_analytics
                        .iter()
                        .map(|&t| {
                            if t > 0 {
                                (t as f64 / max_daily_ana as f64).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            }
                        })
                        .collect()
                } else {
                    vec![0.0; dates.len()]
                };
                let accent_hex = openbot_series_color_hex(&a.provider_id, true, extra_color_idx);
                if !matches!(a.provider_id.as_str(), "codex" | "claude" | "grok") {
                    extra_color_idx += 1;
                }
                ProviderUsageSeries {
                    accent_hex,
                    provider_id: a.provider_id,
                    display_name: a.display_name,
                    input_tokens: a.input_tokens,
                    output_tokens: a.output_tokens,
                    cached_tokens: a.cached_tokens,
                    cost_usd: a.cost_usd,
                    quota_used_ratio: share.clamp(0.0, 1.0),
                    daily_bars,
                    turns: a.turns,
                    models: a.models.into_iter().collect(),
                    has_explicit_quota: false,
                    cache_creation_tokens: a.cache_creation_tokens,
                    analytics_tokens: prov_ana,
                    daily_cost_usd: a.daily_cost,
                    daily_analytics_tokens: daily_analytics,
                }
            })
            .collect();

        let mut models_vec: Vec<UsageModelRow> = model_map.into_values().collect();
        models_vec.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
        });

        let mut agents_vec: Vec<UsageAgentRow> = agent_map.into_values().collect();
        agents_vec.sort_by(|a, b| {
            b.cost_usd
                .partial_cmp(&a.cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.analytics_tokens.cmp(&a.analytics_tokens))
        });

        let mut daily_vec: Vec<UsageDailyRow> = daily_map.into_values().collect();
        daily_vec.sort_by(|a, b| b.date.cmp(&a.date));

        let mut skills_vec: Vec<UsageSkillRow> = skill_map.into_values().collect();
        skills_vec.sort_by(|a, b| b.analytics_tokens.cmp(&a.analytics_tokens).then_with(|| b.loads.cmp(&a.loads)).then_with(|| a.skill_name.cmp(&b.skill_name)));

        // Merge newly observed agents into persistent `available_agents` directory.
        let discovered: Vec<(String, String, String)> = agents_vec
            .iter()
            .map(|a| (a.agent_id.clone(), a.agent_name.clone(), a.provider_id.clone()))
            .collect();

        self.by_model = models_vec;
        self.by_agent = agents_vec;
        self.daily_rows = daily_vec;
        self.by_skill = skills_vec;
        self.date_labels = dates;
        self.total_turns = if self.series.is_empty() { 0 } else { total_turns };
        self.sessions_count = if self.series.is_empty() {
            0
        } else {
            sessions_count.max(if total_turns > 0 { 1 } else { 0 })
        };
        self.user_messages = if self.series.is_empty() { 0 } else { user_messages };
        self.assistant_messages = if self.series.is_empty() { 0 } else { assistant_messages };
        self.cache_creation_tokens = if self.series.is_empty() { 0 } else { total_cache_creation };
        self.collection_started_at = earliest_start;
        self.updated_at = Some(Local::now().format("%Y/%-m/%-d %H:%M:%S").to_string());
        self.is_loading = false;
        self.has_synced = true;
        self.sync_error = None;
        self.hovered_chart_bucket = None;

        if !discovered.is_empty() {
            self.sync_known_agents(discovered);
        } else {
            self.enrich_agent_rows_from_directory();
        }
    }
}

fn infer_provider_from_model(model: &str) -> &'static str {
    let m = model.trim().to_ascii_lowercase();
    let tail = m.rsplit_once('/').map(|(_, t)| t).unwrap_or(&m);
    if tail == "hermes-local-v1" {
        "local_hermes"
    } else if tail.contains("claude") {
        "claude"
    } else if tail.contains("gpt-")
        || tail.contains("codex")
        || tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
    {
        "codex"
    } else if tail.contains("grok") {
        "grok"
    } else if tail.contains("gemini") {
        "antigravity"
    } else if tail.contains("deepseek") {
        "deepseek"
    } else if tail.contains("qwen") {
        "qwen"
    } else if tail.contains("kimi") || tail.contains("moonshot") {
        "kimi"
    } else if tail.contains("glm") {
        "glm"
    } else if tail.contains("minimax") {
        "minimax"
    } else if tail.contains("mistral") || tail.contains("codestral") {
        "mistral"
    } else {
        "other"
    }
}

#[derive(Clone)]
struct ChartSegment {
    provider_id: String,
    display_name: String,
    color_hex: u32,
    value: f64,
}

#[derive(Clone)]
struct ChartBucket {
    label: String,
    full_date_label: String,
    segments: Vec<ChartSegment>,
    total: f64,
}

fn build_openbot_chart_buckets(
    state: &UsageAndCreditsState,
    dark_scheme: bool,
    is_zh: bool,
) -> (Vec<ChartBucket>, f64) {
    let day_count = state.date_labels.len();
    if day_count == 0 {
        return (Vec::new(), 1.0);
    }
    let use_tokens = state.metric_mode == UsageMetricMode::Tokens;

    // Group into daily (<=31d), weekly (90d -> ~13 buckets), or monthly (365d -> ~12 buckets)
    let bucket_size: usize = if state.selected_range_days >= 180 {
        30
    } else if state.selected_range_days >= 60 {
        7
    } else {
        1
    };

    let mut buckets = Vec::new();
    let mut i = 0;
    while i < day_count {
        let end = (i + bucket_size).min(day_count);
        let start_iso = &state.date_labels[i];
        let end_iso = &state.date_labels[end - 1];
        let label = if bucket_size >= 30 {
            format_month_date_openbot(start_iso, is_zh)
        } else {
            format_short_date_openbot(start_iso, is_zh)
        };
        let full_date_label = if end > i + 1 {
            format!(
                "{} – {}",
                format_short_date_openbot(start_iso, is_zh),
                format_short_date_openbot(end_iso, is_zh)
            )
        } else {
            format_full_date_openbot(start_iso, is_zh)
        };
        let mut segments = Vec::new();
        let mut total = 0.0_f64;
        let mut extra_idx = 0usize;
        for s in &state.series {
            let color = openbot_series_color_hex(&s.provider_id, dark_scheme, extra_idx);
            if !matches!(s.provider_id.as_str(), "codex" | "claude" | "grok") {
                extra_idx += 1;
            }
            let mut val = 0.0_f64;
            for d in i..end {
                if use_tokens {
                    val += s.daily_analytics_tokens.get(d).copied().unwrap_or(0) as f64;
                } else {
                    val += s.daily_cost_usd.get(d).copied().unwrap_or(0.0);
                }
            }
            if val > 0.0 {
                segments.push(ChartSegment {
                    provider_id: s.provider_id.clone(),
                    display_name: s.display_name.clone(),
                    color_hex: color,
                    value: val,
                });
                total += val;
            }
        }
        buckets.push(ChartBucket {
            label,
            full_date_label,
            segments,
            total,
        });
        i = end;
    }

    let raw_max = buckets.iter().map(|b| b.total).fold(0.0_f64, f64::max);
    let nice_max = compute_nice_axis_max(raw_max, use_tokens);
    (buckets, nice_max)
}

fn compute_nice_axis_max(raw_max: f64, is_tokens: bool) -> f64 {
    if !raw_max.is_finite() || raw_max <= 0.0 {
        return if is_tokens { 1000.0 } else { 1.0 };
    }
    let exp = raw_max.log10().floor();
    let mag = 10.0_f64.powf(exp);
    let norm = raw_max / mag;
    let step = if norm <= 1.0 {
        1.0
    } else if norm <= 1.2 {
        1.2
    } else if norm <= 1.6 {
        1.6
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.4 {
        2.4
    } else if norm <= 3.2 {
        3.2
    } else if norm <= 3.6 {
        3.6
    } else if norm <= 4.0 {
        4.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 6.0 {
        6.0
    } else if norm <= 8.0 {
        8.0
    } else {
        10.0
    };
    (step * mag).max(raw_max)
}

fn format_short_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}月{}日", d.month(), d.day())
        } else {
            let m = match d.month() {
                1 => "Jan",
                2 => "Feb",
                3 => "Mar",
                4 => "Apr",
                5 => "May",
                6 => "Jun",
                7 => "Jul",
                8 => "Aug",
                9 => "Sep",
                10 => "Oct",
                11 => "Nov",
                _ => "Dec",
            };
            format!("{m} {}", d.day())
        }
    } else if iso_date.len() >= 10 {
        iso_date[5..10].to_string()
    } else {
        iso_date.to_string()
    }
}

fn format_month_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}月", d.month())
        } else {
            match d.month() {
                1 => "Jan",
                2 => "Feb",
                3 => "Mar",
                4 => "Apr",
                5 => "May",
                6 => "Jun",
                7 => "Jul",
                8 => "Aug",
                9 => "Sep",
                10 => "Oct",
                11 => "Nov",
                _ => "Dec",
            }
            .to_string()
        }
    } else {
        format_short_date_openbot(iso_date, is_zh)
    }
}

fn format_full_date_openbot(iso_date: &str, is_zh: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date.trim(), "%Y-%m-%d") {
        if is_zh {
            format!("{}年{}月{}日", d.year(), d.month(), d.day())
        } else {
            format!("{}, {}", format_short_date_openbot(iso_date, false), d.year())
        }
    } else {
        iso_date.to_string()
    }
}

fn paint_openbot_stacked_chart(
    bounds: Bounds<Pixels>,
    buckets: &[ChartBucket],
    max_val: f64,
    hovered_idx: Option<usize>,
    grid_color: Rgba,
    hover_band_color: Rgba,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let top_pad = 6.0_f32;
    let bottom_pad = 2.0_f32;
    let usable_h = (bh - top_pad - bottom_pad).max(4.0);
    let base_y = oy + bh - bottom_pad;

    // 5 subtle horizontal gridlines (0%, 25%, 50%, 75%, 100%)
    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let y = base_y - frac * usable_h;
        window.paint_quad(gpui::fill(
            Bounds::new(point(px(ox), px(y)), size(px(bw), px(1.0))),
            grid_color,
        ));
    }

    if buckets.is_empty() || max_val <= 0.0 {
        return;
    }

    let n = buckets.len() as f32;
    let slot_w = bw / n;
    let bar_w = (slot_w * 0.68).clamp(5.0, 28.0);

    // Subtle vertical cursor band behind the hovered bucket (matches Recharts Tooltip cursor).
    if let Some(h_idx) = hovered_idx {
        if h_idx < buckets.len() {
            let hx = ox + (h_idx as f32) * slot_w;
            window.paint_quad(
                gpui::fill(
                    Bounds::new(point(px(hx), px(oy + top_pad)), size(px(slot_w), px(usable_h))),
                    hover_band_color,
                )
                .corner_radii(px(4.0)),
            );
        }
    }

    for (b_idx, bucket) in buckets.iter().enumerate() {
        if bucket.total <= 0.0 {
            continue;
        }
        let x0 = ox + (b_idx as f32) * slot_w + (slot_w - bar_w) * 0.5;
        let active_segs: Vec<&ChartSegment> =
            bucket.segments.iter().filter(|s| s.value > 0.0).collect();
        let seg_count = active_segs.len();
        let mut cursor_y = base_y;
        for (s_idx, seg) in active_segs.into_iter().enumerate() {
            let h = (((seg.value / max_val) as f32) * usable_h).clamp(3.0, usable_h);
            let y0 = (cursor_y - h).max(oy + top_pad);
            let actual_h = (cursor_y - y0).max(1.0);
            let is_top = s_idx + 1 == seg_count;
            let bar_bounds = Bounds::new(point(px(x0), px(y0)), size(px(bar_w), px(actual_h)));
            let mut quad = gpui::fill(bar_bounds, rgb(seg.color_hex));
            if is_top {
                let r = (bar_w * 0.28).min(4.0).min(actual_h * 0.5);
                quad = quad.corner_radii(Corners {
                    top_left: px(r),
                    top_right: px(r),
                    bottom_right: px(0.0),
                    bottom_left: px(0.0),
                });
            }
            window.paint_quad(quad);
            cursor_y = y0;
        }
    }
}

fn paint_mini_radial_ring(
    bounds: Bounds<Pixels>,
    ratio: f32,
    track: Rgba,
    fill_col: Rgba,
    window: &mut Window,
) {
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let stroke = 2.1_f32;
    let r = (bw.min(bh) * 0.5 - stroke * 0.5 - 0.5).max(2.5);
    let cx_p = f32::from(bounds.origin.x) + bw * 0.5;
    let cy_p = f32::from(bounds.origin.y) + bh * 0.5;
    let draw_arc = |win: &mut Window, sweep: f32, col: Rgba| {
        if sweep <= 0.01 {
            return;
        }
        let steps = ((sweep / TAU) * 32.0).ceil().clamp(4.0, 36.0) as usize;
        let mut pb = PathBuilder::stroke(px(stroke));
        for i in 0..=steps {
            let theta = -FRAC_PI_2 + sweep * (i as f32 / steps as f32);
            let pt = point(px(cx_p + r * theta.cos()), px(cy_p + r * theta.sin()));
            if i == 0 {
                pb.move_to(pt);
            } else {
                pb.line_to(pt);
            }
        }
        if let Ok(path) = pb.build() {
            win.paint_path(path, col);
        }
    };
    draw_arc(window, TAU, track);
    draw_arc(window, TAU * ratio.clamp(0.0, 1.0), fill_col);
}

fn paint_stroke_segments(
    ox: f32,
    oy: f32,
    scale: f32,
    stroke_px: f32,
    pts: &[(f32, f32)],
    color: Rgba,
    window: &mut Window,
) {
    if pts.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::stroke(px(stroke_px));
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// Crisp Lucide-style CPU microchip icon (`16×16` viewBox).
fn paint_cpu_chip_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.3 * s).max(1.1);
    // Outer IC package square (3.5..12.5)
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(3.5, 3.5), (12.5, 3.5), (12.5, 12.5), (3.5, 12.5), (3.5, 3.5)],
        color,
        window,
    );
    // Solid inner silicon die square (6.2..9.8)
    window.paint_quad(
        gpui::fill(
            Bounds::new(
                point(px(ox + 6.2 * s), px(oy + 6.2 * s)),
                size(px(3.6 * s), px(3.6 * s)),
            ),
            color,
        )
        .corner_radii(px(0.8 * s)),
    );
    // Crisp cardinal pins (2 per side)
    for pin in [
        [(6.0, 1.4), (6.0, 3.5)],
        [(10.0, 1.4), (10.0, 3.5)],
        [(6.0, 12.5), (6.0, 14.6)],
        [(10.0, 12.5), (10.0, 14.6)],
        [(1.4, 6.0), (3.5, 6.0)],
        [(1.4, 10.0), (3.5, 10.0)],
        [(12.5, 6.0), (14.6, 6.0)],
        [(12.5, 10.0), (14.6, 10.0)],
    ] {
        paint_stroke_segments(ox, oy, s, sw, &pin, color, window);
    }
}

/// Crisp Lucide-style RAM module icon (`16×16` viewBox).
fn paint_ram_stick_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.35 * s).max(1.1);
    // Board outline
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 4.0), (14.0, 4.0), (14.0, 10.5), (2.0, 10.5), (2.0, 4.0)],
        color,
        window,
    );
    // Memory chips & contact teeth
    for seg in [
        [(5.0, 6.2), (5.0, 8.3)],
        [(8.0, 6.2), (8.0, 8.3)],
        [(11.0, 6.2), (11.0, 8.3)],
        [(4.5, 10.5), (4.5, 13.0)],
        [(8.0, 10.5), (8.0, 13.0)],
        [(11.5, 10.5), (11.5, 13.0)],
    ] {
        paint_stroke_segments(ox, oy, s, sw, &seg, color, window);
    }
}

/// Crisp Lucide-style HardDrive / Disk icon (`16×16` viewBox).
fn paint_disk_drive_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 9.0), (4.0, 3.5), (12.0, 3.5), (14.0, 9.0)],
        color,
        window,
    );
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.0, 9.0), (14.0, 9.0), (14.0, 13.0), (2.0, 13.0), (2.0, 9.0)],
        color,
        window,
    );
    paint_stroke_segments(ox, oy, s, sw, &[(4.5, 11.0), (5.5, 11.0)], color, window);
    paint_stroke_segments(ox, oy, s, sw, &[(7.5, 11.0), (8.5, 11.0)], color, window);
}

/// Crisp Lucide-style `RotateCw` refresh icon (`16×16` viewBox).
fn paint_refresh_cw_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 16.0;
    let sw = (1.45 * s).max(1.2);
    let cx = ox + 8.0 * s;
    let cy = oy + 8.0 * s;
    let r = 5.0 * s;
    let start = -0.55_f32; // upper-right
    let sweep = -TAU * 0.78;
    let steps = 24usize;
    let mut pb = PathBuilder::stroke(px(sw));
    for i in 0..=steps {
        let theta = start + sweep * (i as f32 / steps as f32);
        let p = point(px(cx + r * theta.cos()), px(cy + r * theta.sin()));
        if i == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
    // Arrowhead at upper-right
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(13.2, 2.8), (12.8, 6.2), (9.5, 5.9)],
        color,
        window,
    );
}

/// Crisp chevron-down icon (`12×12` viewBox) for OpenBot dropdown triggers.
fn paint_chevron_down_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 12.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(2.8, 4.5), (6.0, 7.8), (9.2, 4.5)],
        color,
        window,
    );
}

/// Crisp chevron-right icon (`12×12` viewBox) for clickable Disk row in Machine popover.
fn paint_chevron_right_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 12.0;
    let sw = (1.35 * s).max(1.1);
    paint_stroke_segments(
        ox,
        oy,
        s,
        sw,
        &[(4.5, 2.8), (7.8, 6.0), (4.5, 9.2)],
        color,
        window,
    );
}

/// OpenBot machine-resource alert thresholds (`packages/contracts/src/ipc-machine-resources.ts`):
/// `cpuPercent: 95`, `memoryPercent: 90`, `diskPercent: 90`.
/// Normal stays calm monochrome secondary ink; Warning is amber; Danger (`>= max(95, level + 10)`) is red.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MachineAlertLevel {
    Normal,
    Warning,
    Danger,
}

fn machine_alert_level(pct: f32, warn_threshold: f32) -> MachineAlertLevel {
    let danger_threshold = 95.0_f32.max(warn_threshold + 10.0).min(99.0);
    if pct >= danger_threshold && pct >= warn_threshold + 5.0 {
        MachineAlertLevel::Danger
    } else if pct >= warn_threshold {
        MachineAlertLevel::Warning
    } else {
        MachineAlertLevel::Normal
    }
}

fn machine_tone_colors(
    level: MachineAlertLevel,
    dark: bool,
    neutral_fill: Rgba,
    neutral_text: Rgba,
) -> (Rgba, Rgba) {
    match level {
        MachineAlertLevel::Normal => (neutral_fill, neutral_text),
        MachineAlertLevel::Warning => (
            rgb(if dark { 0xFF9412 } else { 0xF08A00 }),
            rgb(if dark { 0xFF9412 } else { 0x9C5200 }),
        ),
        MachineAlertLevel::Danger => {
            let c = rgb(if dark { 0xFD2F3B } else { 0xE8222D });
            (c, c)
        }
    }
}


pub fn render_library_panel(state: &LibraryPanelState, palette: &OpenBotPalette) -> Div {
    let text_primary = palette.text_primary();
    let text_secondary = palette.text_secondary();
    div()
        .flex_1()
        .size_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_primary)
                .child("Fabushi Storage & Machine Resources"),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(text_secondary)
                .child(format!(
                    "CPU: {:.0}% · RAM: {:.0}% · Disk: {:.0}% · Local data: {:.1} MB",
                    state.resources.cpu_percent_or_zero(),
                    state.resources.memory_percent().unwrap_or(0.0),
                    state.resources.disk_percent().unwrap_or(0.0),
                    (state.storage.used_bytes as f64) / (1024.0 * 1024.0)
                )),
        )
}

pub fn render_usage_and_credits(state: &UsageAndCreditsState, palette: &OpenBotPalette) -> Div {
    let text_primary = palette.text_primary();
    let text_secondary = palette.text_secondary();
    div()
        .flex_1()
        .size_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_primary)
                .child("Fabushi Usage & Credits"),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(text_secondary)
                .child(format!(
                    "Window: {}d · Cost: ${:.4} · Tokens: {} · Credits: {}",
                    state.selected_range_days,
                    state.total_cost_usd(),
                    state.total_tokens(),
                    state.wallet_balance_credits
                )),
        )
}

pub fn render_usage_and_credits_interactive<V: 'static>(
    state: &UsageAndCreditsState,
    palette: &OpenBotPalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: fn(&mut V, UsageAndCreditsUiAction, &mut Context<V>),
) -> Div {
    let is_zh = lang_id.starts_with("zh");
    let text_primary = palette.text_primary();
    let text_secondary = palette.text_secondary();
    let surface = palette.bg_surface();
    let border = palette.border();
    div()
        .flex_1()
        .size_full()
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_primary)
                        .child(tr_str(lang_id, "Fabushi 用量与额度", "Fabushi Usage & Credits")),
                )
                .child(
                    div()
                        .id("fabushi-usage-refresh-btn")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(surface)
                        .border_1()
                        .border_color(border)
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(text_primary)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            on_action(this, UsageAndCreditsUiAction::Refresh, cx);
                        }))
                        .child(if is_zh { "刷新" } else { "Refresh" }),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(text_secondary)
                .child(format!(
                    "{}: {}d · {}: ${:.4} · Tokens: {} · CPU {:.0}% · RAM {:.0}%",
                    if is_zh { "统计周期" } else { "Window" },
                    state.selected_range_days,
                    if is_zh { "总费用" } else { "Total Cost" },
                    state.total_cost_usd(),
                    state.total_tokens(),
                    state.machine.cpu_percent_or_zero(),
                    state.machine.memory_percent().unwrap_or(0.0),
                )),
        )
}
