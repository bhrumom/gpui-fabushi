//! Multi-upstream hosted inference routing pool, model-ID translation, round-robin key rotation,
//! and exponential-backoff circuit breaker (`15s -> 30s -> 60s -> 300s`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::str::FromStr;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui_telegram_proto::HostedModelDescriptor;
use serde::{Deserialize, Serialize};

use crate::catalog::{
    CatalogOverride, canonical_model_id, lookup_model, model_catalog_with_override,
};
use crate::error::SubscriptionError;
use crate::routing_presets::{discover_vendor_targets, env_non_empty};

/// JSON array environment variable specifying full multi-provider hosted upstreams.
pub const ENV_HOSTED_UPSTREAMS_JSON: &str = "FABUSHI_HOSTED_UPSTREAMS_JSON";
/// Legacy single-upstream base URL (highest priority `0` when explicitly set).
pub const ENV_LEGACY_UPSTREAM_BASE_URL: &str = "FABUSHI_HOSTED_UPSTREAM_BASE_URL";
/// Legacy single-upstream API key.
pub const ENV_LEGACY_UPSTREAM_API_KEY: &str = "FABUSHI_HOSTED_UPSTREAM_API_KEY";
/// Legacy single-upstream vendor kind (defaults to `"openai"`).
pub const ENV_LEGACY_UPSTREAM_KIND: &str = "FABUSHI_HOSTED_UPSTREAM_KIND";

/// Default upstream cost multiplier (`10_000 bps = 1.0x` catalog list price).
pub const DEFAULT_COST_MULTIPLIER_BPS: u32 = 10_000;
/// Priority assigned to the legacy explicit single-upstream override (`0` = highest).
pub const PRIORITY_LEGACY_OVERRIDE: u32 = 0;
/// Priority assigned to auto-discovered direct vendor upstreams.
pub const PRIORITY_DIRECT_VENDOR: u32 = 10;
/// Priority assigned to auto-discovered OpenRouter universal failover upstream.
pub const PRIORITY_OPENROUTER_FALLBACK: u32 = 50;
/// Default priority when omitted in `FABUSHI_HOSTED_UPSTREAMS_JSON`.
pub const PRIORITY_JSON_DEFAULT: u32 = 100;

/// Circuit-breaker backoff steps (`15s -> 30s -> 60s -> 300s`).
pub const COOLDOWN_STEP_1_MS: i64 = 15_000;
pub const COOLDOWN_STEP_2_MS: i64 = 30_000;
pub const COOLDOWN_STEP_3_MS: i64 = 60_000;
pub const COOLDOWN_STEP_MAX_MS: i64 = 300_000;

/// Supported upstream provider adapters for the hosted Fabushi inference gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedUpstreamKind {
    #[serde(alias = "openai")]
    OpenAi,
    Anthropic,
    #[serde(alias = "gemini")]
    Google,
    #[serde(alias = "openrouter")]
    OpenRouter,
    #[serde(alias = "deepseek")]
    DeepSeek,
    #[serde(alias = "dashscope", alias = "qwen")]
    DashScope,
    #[serde(alias = "glm")]
    Zhipu,
    #[serde(alias = "kimi")]
    Moonshot,
    #[serde(alias = "minimax")]
    MiniMax,
    #[serde(alias = "grok")]
    Xai,
    Custom,
}

impl HostedUpstreamKind {
    /// Canonical lowercase identifier for logs, telemetry, and wire JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::OpenRouter => "openrouter",
            Self::DeepSeek => "deepseek",
            Self::DashScope => "dashscope",
            Self::Zhipu => "zhipu",
            Self::Moonshot => "moonshot",
            Self::MiniMax => "minimax",
            Self::Xai => "xai",
            Self::Custom => "custom",
        }
    }

    /// Official default API base URL for this upstream provider.
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::Google => "https://generativelanguage.googleapis.com/v1beta",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::DeepSeek => "https://api.deepseek.com/v1",
            Self::DashScope => "https://dashscope.aliyuncs.com/compatible-mode/v1",
            Self::Zhipu => "https://open.bigmodel.cn/api/paas/v4",
            Self::Moonshot => "https://api.moonshot.cn/v1",
            Self::MiniMax => "https://api.minimax.chat/v1",
            Self::Xai => "https://api.x.ai/v1",
            Self::Custom => "",
        }
    }

    /// Wire protocol family expected by the upstream (`"openai"`, `"anthropic"`, or `"gemini"`).
    pub const fn protocol_family(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Google => "gemini",
            Self::OpenAi
            | Self::OpenRouter
            | Self::DeepSeek
            | Self::DashScope
            | Self::Zhipu
            | Self::Moonshot
            | Self::MiniMax
            | Self::Xai
            | Self::Custom => "openai",
        }
    }

    /// Catalog vendor name natively owned by this upstream kind (used to prefer native
    /// direct providers over cross-vendor hosts at equal priority).
    pub const fn native_vendor_name(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("openai"),
            Self::Anthropic => Some("anthropic"),
            Self::Google => Some("google"),
            Self::DeepSeek => Some("deepseek"),
            Self::DashScope => Some("qwen"),
            Self::Zhipu => Some("zhipu"),
            Self::Moonshot => Some("moonshot"),
            Self::MiniMax => Some("minimax"),
            Self::Xai => Some("xai"),
            Self::OpenRouter | Self::Custom => None,
        }
    }
}

impl fmt::Display for HostedUpstreamKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HostedUpstreamKind {
    type Err = SubscriptionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" | "open_ai" => Ok(Self::OpenAi),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "google" | "gemini" => Ok(Self::Google),
            "openrouter" | "open_router" => Ok(Self::OpenRouter),
            "deepseek" | "deep_seek" => Ok(Self::DeepSeek),
            "dashscope" | "dash_scope" | "qwen" => Ok(Self::DashScope),
            "zhipu" | "glm" | "bigmodel" => Ok(Self::Zhipu),
            "moonshot" | "kimi" => Ok(Self::Moonshot),
            "minimax" | "mini_max" => Ok(Self::MiniMax),
            "xai" | "x_ai" | "grok" => Ok(Self::Xai),
            "custom" => Ok(Self::Custom),
            other => Err(SubscriptionError::InvalidInput(format!(
                "unknown hosted upstream kind: `{other}`"
            ))),
        }
    }
}

fn default_priority() -> u32 {
    PRIORITY_JSON_DEFAULT
}
fn default_weight() -> u32 {
    100
}
fn default_enabled() -> bool {
    true
}
fn default_cost_multiplier_bps() -> u32 {
    DEFAULT_COST_MULTIPLIER_BPS
}

/// Configured upstream endpoint participating in the hosted Fabushi routing pool.
///
/// Lower `priority` values are attempted first (`0` = highest priority). Within equal priority,
/// higher `weight` values are preferred.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedUpstreamTarget {
    pub id: String,
    pub kind: HostedUpstreamKind,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_keys: Vec<String>,
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub model_map: BTreeMap<String, String>,
    #[serde(default = "default_cost_multiplier_bps")]
    pub upstream_cost_multiplier_bps: u32,
    #[serde(default)]
    pub supports_all_models: bool,
}

impl fmt::Debug for HostedUpstreamTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedUpstreamTarget")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_keys_count", &self.api_keys.len())
            .field("priority", &self.priority)
            .field("weight", &self.weight)
            .field("enabled", &self.enabled)
            .field("model_map_len", &self.model_map.len())
            .field(
                "upstream_cost_multiplier_bps",
                &self.upstream_cost_multiplier_bps,
            )
            .field("supports_all_models", &self.supports_all_models)
            .finish()
    }
}

impl HostedUpstreamTarget {
    fn normalized(mut self) -> Self {
        self.id = self.id.trim().to_string();
        self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if self.base_url.is_empty() {
            self.base_url = self.kind.default_base_url().to_string();
        }
        self.api_keys = self
            .api_keys
            .into_iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .collect();
        self
    }

    fn resolve_upstream_model(&self, logical_model_id: &str) -> Option<String> {
        let raw = logical_model_id.trim();
        if raw.is_empty() {
            return None;
        }
        let stripped = raw
            .split_once('/')
            .map_or(raw, |(_, suffix)| suffix.trim());
        let canonical = canonical_model_id(raw);

        for candidate in [Some(raw), Some(stripped), canonical.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some((_, mapped)) = self
                .model_map
                .iter()
                .find(|(k, _)| k.trim().eq_ignore_ascii_case(candidate))
            {
                return Some(mapped.clone());
            }
        }

        if self.supports_all_models {
            return Some(raw.to_string());
        }
        None
    }
}

/// Concrete upstream dispatch route selected for a single inference attempt.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedUpstreamRoute {
    pub upstream_id: String,
    pub vendor_kind: HostedUpstreamKind,
    pub base_url: String,
    pub api_key: String,
    pub key_index: usize,
    pub upstream_model_id: String,
    pub cost_multiplier_bps: u32,
}

impl fmt::Debug for ResolvedUpstreamRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedUpstreamRoute")
            .field("upstream_id", &self.upstream_id)
            .field("vendor_kind", &self.vendor_kind)
            .field("base_url", &self.base_url)
            .field("api_key", &if self.api_key.is_empty() { "<empty>" } else { "[REDACTED]" })
            .field("key_index", &self.key_index)
            .field("upstream_model_id", &self.upstream_model_id)
            .field("cost_multiplier_bps", &self.cost_multiplier_bps)
            .finish()
    }
}

#[derive(Debug, Clone, Default)]
struct UpstreamHealthEntry {
    consecutive_failures: u32,
    total_successes: u64,
    total_failures: u64,
    cooldown_until_ms: i64,
    last_success_ms: Option<i64>,
    last_failure_ms: Option<i64>,
    last_error: Option<String>,
}

/// Read-only operational snapshot of one upstream's circuit-breaker health state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamHealthSnapshot {
    pub upstream_id: String,
    pub healthy: bool,
    pub consecutive_failures: u32,
    pub total_successes: u64,
    pub total_failures: u64,
    pub cooldown_until_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Thread-safe, pure-Rust in-memory circuit breaker shared across gateway routes and Admin ops.
///
/// Consecutive failures trigger exponential cooldown windows:
/// `1 -> 15s`, `2 -> 30s`, `3 -> 60s`, `>= 4 -> 300s`. A single success resets the breaker.
#[derive(Debug, Default)]
pub struct UpstreamHealthTracker {
    entries: RwLock<BTreeMap<String, UpstreamHealthEntry>>,
}

impl UpstreamHealthTracker {
    /// Creates an empty healthy tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the backoff cooldown duration in milliseconds for `consecutive_failures`.
    pub const fn cooldown_for_failures(consecutive_failures: u32) -> i64 {
        match consecutive_failures {
            0 => 0,
            1 => COOLDOWN_STEP_1_MS,
            2 => COOLDOWN_STEP_2_MS,
            3 => COOLDOWN_STEP_3_MS,
            _ => COOLDOWN_STEP_MAX_MS,
        }
    }

    /// Marks `upstream_id` healthy and resets its consecutive failure counter.
    pub fn record_success(&self, upstream_id: &str, now_ms: i64) {
        let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(upstream_id.to_string()).or_default();
        entry.consecutive_failures = 0;
        entry.cooldown_until_ms = 0;
        entry.total_successes = entry.total_successes.saturating_add(1);
        entry.last_success_ms = Some(now_ms);
        entry.last_error = None;
    }

    /// Records a transport, 429, or 5xx failure on `upstream_id` and returns `cooldown_until_ms`.
    pub fn record_failure(
        &self,
        upstream_id: &str,
        now_ms: i64,
        reason: Option<&str>,
    ) -> i64 {
        let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(upstream_id.to_string()).or_default();
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.total_failures = entry.total_failures.saturating_add(1);
        let cooldown_ms = Self::cooldown_for_failures(entry.consecutive_failures);
        entry.cooldown_until_ms = now_ms.saturating_add(cooldown_ms);
        entry.last_failure_ms = Some(now_ms);
        entry.last_error = reason.map(|s| s.chars().take(240).collect());
        entry.cooldown_until_ms
    }

    /// Returns `true` if `upstream_id` is not currently in a circuit-breaker cooldown at `now_ms`.
    pub fn is_healthy(&self, upstream_id: &str, now_ms: i64) -> bool {
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        match map.get(upstream_id) {
            None => true,
            Some(entry) => entry.consecutive_failures == 0 || now_ms >= entry.cooldown_until_ms,
        }
    }

    /// Returns the stored `cooldown_until_ms` timestamp for `upstream_id` (`0` if never failed).
    pub fn cooldown_until_ms(&self, upstream_id: &str) -> i64 {
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        map.get(upstream_id)
            .map_or(0, |entry| entry.cooldown_until_ms)
    }

    /// Returns a deterministic snapshot of all tracked upstreams evaluated at `now_ms`.
    pub fn status_snapshot(&self, now_ms: i64) -> Vec<UpstreamHealthSnapshot> {
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .map(|(id, entry)| UpstreamHealthSnapshot {
                upstream_id: id.clone(),
                healthy: entry.consecutive_failures == 0 || now_ms >= entry.cooldown_until_ms,
                consecutive_failures: entry.consecutive_failures,
                total_successes: entry.total_successes,
                total_failures: entry.total_failures,
                cooldown_until_ms: entry.cooldown_until_ms,
                last_success_ms: entry.last_success_ms,
                last_failure_ms: entry.last_failure_ms,
                last_error: entry.last_error.clone(),
            })
            .collect()
    }

    /// Resets circuit-breaker state for a single upstream.
    pub fn reset(&self, upstream_id: &str) {
        let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
        map.remove(upstream_id);
    }

    /// Clears all circuit-breaker entries.
    pub fn clear(&self) {
        let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
        map.clear();
    }
}

/// Multi-provider hosted inference routing pool with priority ordering, model mapping,
/// round-robin API key rotation, and circuit-breaker filtering.
pub struct HostedRoutingPool {
    targets: Vec<HostedUpstreamTarget>,
    rr_counter: AtomicUsize,
}

impl Clone for HostedRoutingPool {
    fn clone(&self) -> Self {
        Self {
            targets: self.targets.clone(),
            rr_counter: AtomicUsize::new(self.rr_counter.load(Ordering::Relaxed)),
        }
    }
}

impl Default for HostedRoutingPool {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            rr_counter: AtomicUsize::new(0),
        }
    }
}

impl fmt::Debug for HostedRoutingPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedRoutingPool")
            .field("targets", &self.targets)
            .finish()
    }
}

impl HostedRoutingPool {
    /// Builds a routing pool from explicit [`HostedUpstreamTarget`] definitions.
    pub fn from_targets(targets: Vec<HostedUpstreamTarget>) -> Self {
        let mut normalized: Vec<HostedUpstreamTarget> = targets
            .into_iter()
            .map(HostedUpstreamTarget::normalized)
            .filter(|t| !t.id.is_empty() && !t.base_url.is_empty())
            .collect();
        normalized.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| Reverse(a.weight).cmp(&Reverse(b.weight)))
                .then_with(|| a.id.cmp(&b.id))
        });
        Self {
            targets: normalized,
            rr_counter: AtomicUsize::new(0),
        }
    }

    /// Builds a routing pool from an env lookup closure, failing strictly if
    /// `FABUSHI_HOSTED_UPSTREAMS_JSON` is present but malformed.
    pub fn try_from_env_lookup<F>(lookup: F) -> Result<Self, SubscriptionError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut targets = Vec::new();
        let mut seen_ids = HashSet::new();

        // (c) Legacy single-slot override gets priority 0 so existing tests/configs win.
        if let Some(base_url) = env_non_empty(&lookup, ENV_LEGACY_UPSTREAM_BASE_URL) {
            let api_key = env_non_empty(&lookup, ENV_LEGACY_UPSTREAM_API_KEY).unwrap_or_default();
            let kind = env_non_empty(&lookup, ENV_LEGACY_UPSTREAM_KIND)
                .and_then(|s| HostedUpstreamKind::from_str(&s).ok())
                .unwrap_or(HostedUpstreamKind::OpenAi);
            let mut api_keys = Vec::new();
            if !api_key.is_empty() {
                api_keys.push(api_key);
            }
            let legacy = HostedUpstreamTarget {
                id: "legacy-hosted-upstream".to_string(),
                kind,
                base_url,
                api_keys,
                priority: PRIORITY_LEGACY_OVERRIDE,
                weight: 100,
                enabled: true,
                model_map: BTreeMap::new(),
                upstream_cost_multiplier_bps: DEFAULT_COST_MULTIPLIER_BPS,
                supports_all_models: true,
            };
            seen_ids.insert(legacy.id.clone());
            targets.push(legacy);
        }

        // (a) Full multi-provider JSON config (`FABUSHI_HOSTED_UPSTREAMS_JSON`).
        if let Some(raw_json) = env_non_empty(&lookup, ENV_HOSTED_UPSTREAMS_JSON) {
            let parsed: Vec<HostedUpstreamTarget> = serde_json::from_str(&raw_json).map_err(|e| {
                SubscriptionError::InvalidInput(format!(
                    "invalid {ENV_HOSTED_UPSTREAMS_JSON}: {e}"
                ))
            })?;
            for item in parsed {
                let norm = item.normalized();
                if !norm.id.is_empty() && seen_ids.insert(norm.id.clone()) {
                    targets.push(norm);
                }
            }
        }

        // (b) Auto-discovered direct vendor env keys + OpenRouter fallback.
        for auto in discover_vendor_targets(&lookup) {
            if !seen_ids.contains(&auto.id) {
                seen_ids.insert(auto.id.clone());
                targets.push(auto);
            }
        }

        Ok(Self::from_targets(targets))
    }

    /// Best-effort pool construction from an env lookup closure (ignores malformed JSON array
    /// while still loading legacy and direct vendor env keys).
    pub fn from_env_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        match Self::try_from_env_lookup(&lookup) {
            Ok(pool) => pool,
            Err(_) => {
                // Retry without malformed JSON so direct vendor / legacy keys remain usable.
                Self::try_from_env_lookup(|k| {
                    if k == ENV_HOSTED_UPSTREAMS_JSON {
                        None
                    } else {
                        lookup(k)
                    }
                })
                .unwrap_or_default()
            }
        }
    }

    /// Strict construction from the current process environment.
    pub fn try_from_env() -> Result<Self, SubscriptionError> {
        Self::try_from_env_lookup(|k| std::env::var(k).ok())
    }

    /// Best-effort construction from the current process environment.
    pub fn from_env() -> Self {
        Self::from_env_lookup(|k| std::env::var(k).ok())
    }

    /// Returns `true` when no enabled upstream target is configured.
    pub fn is_empty(&self) -> bool {
        !self.targets.iter().any(|t| t.enabled && !t.base_url.is_empty())
    }

    /// Returns `true` when at least one enabled upstream target is configured.
    pub fn is_ready(&self) -> bool {
        !self.is_empty()
    }

    /// Returns all configured targets sorted by `(priority ASC, weight DESC, id ASC)`.
    pub fn targets(&self) -> &[HostedUpstreamTarget] {
        &self.targets
    }

    /// Returns `true` if at least one enabled target can serve `model_id` (ignoring cooldown).
    pub fn supports_model(&self, model_id: &str) -> bool {
        self.targets
            .iter()
            .any(|t| t.enabled && t.resolve_upstream_model(model_id).is_some())
    }

    /// Resolves healthy candidate routes for `model_id`, ordered by priority (preferring native
    /// vendor targets over cross-vendor resellers at equal priority) with round-robin key
    /// selection across each target's configured `api_keys`.
    pub fn resolve_candidates(
        &self,
        model_id: &str,
        health_tracker: &UpstreamHealthTracker,
        now_ms: i64,
    ) -> Vec<ResolvedUpstreamRoute> {
        let seq = self.rr_counter.fetch_add(1, Ordering::Relaxed);
        let model_vendor = lookup_model(model_id).map(|m| m.vendor);
        let mut matched: Vec<(&HostedUpstreamTarget, ResolvedUpstreamRoute)> = self
            .targets
            .iter()
            .filter(|t| t.enabled && health_tracker.is_healthy(&t.id, now_ms))
            .filter_map(|t| build_route(t, model_id, seq).map(|r| (t, r)))
            .collect();
        matched.sort_by(|(a, _), (b, _)| {
            let a_native = is_native_target(a.kind, model_vendor.as_deref());
            let b_native = is_native_target(b.kind, model_vendor.as_deref());
            a.priority
                .cmp(&b.priority)
                .then_with(|| (!a_native).cmp(&(!b_native)))
                .then_with(|| Reverse(a.weight).cmp(&Reverse(b.weight)))
                .then_with(|| a.id.cmp(&b.id))
        });
        matched.into_iter().map(|(_, r)| r).collect()
    }

    /// Like [`Self::resolve_candidates`], but if every matching target is currently in cooldown,
    /// returns the single target whose cooldown expires soonest as a half-open probe.
    pub fn resolve_candidates_with_fallback(
        &self,
        model_id: &str,
        health_tracker: &UpstreamHealthTracker,
        now_ms: i64,
    ) -> Vec<ResolvedUpstreamRoute> {
        let healthy = self.resolve_candidates(model_id, health_tracker, now_ms);
        if !healthy.is_empty() {
            return healthy;
        }
        let seq = self.rr_counter.fetch_add(1, Ordering::Relaxed);
        self.targets
            .iter()
            .filter(|t| t.enabled && t.resolve_upstream_model(model_id).is_some())
            .min_by_key(|t| health_tracker.cooldown_until_ms(&t.id))
            .and_then(|t| build_route(t, model_id, seq))
            .into_iter()
            .collect()
    }

    /// Builds the full dynamic [`HostedModelDescriptor`] list reflecting live route availability.
    pub fn hosted_model_descriptors(
        &self,
        overrides: Option<&CatalogOverride>,
    ) -> Vec<HostedModelDescriptor> {
        model_catalog_with_override(overrides)
            .into_iter()
            .map(|entry| {
                let available = self.supports_model(&entry.model_id);
                entry.to_hosted_descriptor(available)
            })
            .collect()
    }
}

fn build_route(
    target: &HostedUpstreamTarget,
    model_id: &str,
    rr_seq: usize,
) -> Option<ResolvedUpstreamRoute> {
    let upstream_model_id = target.resolve_upstream_model(model_id)?;
    let (key_index, api_key) = if target.api_keys.is_empty() {
        (0, String::new())
    } else {
        let idx = rr_seq % target.api_keys.len();
        (idx, target.api_keys[idx].clone())
    };
    Some(ResolvedUpstreamRoute {
        upstream_id: target.id.clone(),
        vendor_kind: target.kind,
        base_url: target.base_url.clone(),
        api_key,
        key_index,
        upstream_model_id,
        cost_multiplier_bps: target.upstream_cost_multiplier_bps,
    })
}

fn is_native_target(kind: HostedUpstreamKind, model_vendor: Option<&str>) -> bool {
    match (kind.native_vendor_name(), model_vendor) {
        (Some(native), Some(vendor)) => native.eq_ignore_ascii_case(vendor),
        _ => false,
    }
}
