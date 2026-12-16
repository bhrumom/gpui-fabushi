use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use thiserror::Error;

/// Multi-account / multi-member routing strategy modeled after Magpie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    #[default]
    Smart,
    Order,
    Rotate,
    Usage,
    Pace,
    Cheapest,
    Drain,
    Fastest,
}

impl RoutingStrategy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Order => "order",
            Self::Rotate => "rotate",
            Self::Usage => "usage",
            Self::Pace => "pace",
            Self::Cheapest => "cheapest",
            Self::Drain => "drain",
            Self::Fastest => "fastest",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "smart" => Some(Self::Smart),
            "order" | "ordered" => Some(Self::Order),
            "rotate" | "round_robin" => Some(Self::Rotate),
            "usage" | "least_used" => Some(Self::Usage),
            "pace" => Some(Self::Pace),
            "cheapest" | "cheap" => Some(Self::Cheapest),
            "drain" => Some(Self::Drain),
            "fastest" | "lowest_latency" | "latency" => Some(Self::Fastest),
            _ => None,
        }
    }

    pub fn all() -> &'static [RoutingStrategy] {
        &[
            Self::Smart,
            Self::Order,
            Self::Rotate,
            Self::Usage,
            Self::Pace,
            Self::Cheapest,
            Self::Drain,
            Self::Fastest,
        ]
    }
}

fn default_weight() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_sticky_ttl_ms() -> i64 {
    300_000
}

/// One candidate target inside a `RoutingGroup`.
/// `target` may be `"<provider_id>/<model>"`, `"<provider_id>"`, or `"group/<nested_id>"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingGroupMember {
    pub target: String,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_1m: Option<f64>,
    #[serde(default)]
    pub free: bool,
}

impl RoutingGroupMember {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            weight: 1,
            enabled: true,
            input_cost_per_1m: None,
            output_cost_per_1m: None,
            free: false,
        }
    }
}

/// Virtual model group addressable via `group/<id>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub strategy: RoutingStrategy,
    #[serde(default)]
    pub members: Vec<RoutingGroupMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_fast_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_deep_model: Option<String>,
    #[serde(default = "default_sticky_ttl_ms")]
    pub sticky_ttl_ms: i64,
}

impl RoutingGroup {
    pub fn new(id: impl Into<String>, name: impl Into<String>, strategy: RoutingStrategy) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            strategy,
            members: Vec::new(),
            intent_fast_model: None,
            intent_deep_model: None,
            sticky_ttl_ms: default_sticky_ttl_ms(),
        }
    }

    pub fn canonical_id(&self) -> String {
        self.id
            .trim()
            .strip_prefix("group/")
            .unwrap_or(self.id.trim())
            .to_string()
    }

    pub fn qualified_model_name(&self) -> String {
        format!("group/{}", self.canonical_id())
    }
}

/// Runtime seat accounting with 3600s half-life exponential usage decay and cooldown tracking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RouteSeatMetrics {
    pub weighted_tokens: f64,
    pub last_decay_ms: i64,
    pub total_requests: u64,
    pub cooldown_until_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<u16>,
    pub consecutive_failures: u32,
    pub quota_used_pct: f64,
    pub reset_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
}

impl RouteSeatMetrics {
    /// Decayed token usage with a 3600-second half-life.
    pub fn decayed_usage(&self, now_ms: i64) -> f64 {
        if self.weighted_tokens <= 0.0 {
            return 0.0;
        }
        let elapsed_secs = ((now_ms - self.last_decay_ms).max(0) as f64) / 1000.0;
        self.weighted_tokens * 0.5_f64.powf(elapsed_secs / 3600.0)
    }

    pub fn is_in_cooldown(&self, now_ms: i64) -> bool {
        now_ms < self.cooldown_until_ms
    }

    pub fn record_usage(&mut self, tokens: u64, latency_ms: Option<u64>, now_ms: i64) {
        let decayed = if self.last_decay_ms > 0 {
            self.decayed_usage(now_ms)
        } else {
            self.weighted_tokens
        };
        self.weighted_tokens = decayed + (tokens as f64);
        self.last_decay_ms = now_ms;
        self.total_requests = self.total_requests.saturating_add(1);
        self.consecutive_failures = 0;
        self.cooldown_until_ms = 0;
        self.last_status = Some(200);
        if let Some(ms) = latency_ms {
            self.last_latency_ms = Some(ms);
        }
    }

    pub fn record_metrics(
        &mut self,
        tokens: u64,
        latency_ms: Option<u64>,
        ttft_ms: Option<u64>,
        tps: Option<f64>,
        now_ms: i64,
    ) {
        self.record_usage(tokens, latency_ms, now_ms);
        if let Some(ms) = ttft_ms {
            self.ttft_ms = Some(ms);
        }
        if let Some(rate) = tps {
            self.tps = Some(rate);
        }
    }

    pub fn record_failure(
        &mut self,
        status: Option<u16>,
        retry_after_secs: Option<u64>,
        now_ms: i64,
    ) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_status = status;

        let cooldown_ms = if let Some(secs) = retry_after_secs {
            (secs as i64).saturating_mul(1_000).max(1_000)
        } else {
            match status {
                Some(401) | Some(403) => {
                    let shift = self.consecutive_failures.saturating_sub(1).min(6);
                    (5_000i64.saturating_mul(1i64 << shift)).min(300_000)
                }
                Some(402) => 300_000,
                Some(429) => {
                    let shift = self.consecutive_failures.saturating_sub(1).min(7);
                    (5_000i64.saturating_mul(1i64 << shift)).min(900_000)
                }
                Some(code) if code >= 500 => {
                    let shift = self.consecutive_failures.saturating_sub(1).min(6);
                    (3_000i64.saturating_mul(1i64 << shift)).min(300_000)
                }
                _ => 0,
            }
        };
        if cooldown_ms > 0 {
            self.cooldown_until_ms = now_ms.saturating_add(cooldown_ms);
        }
    }
}

/// Category of circuit breaker rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestKind {
    QuotaRest,
    CreditRest,
    RateRest,
    OverloadRest,
}

impl RestKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::QuotaRest => "quota_rest",
            Self::CreditRest => "credit_rest",
            Self::RateRest => "rate_rest",
            Self::OverloadRest => "overload_rest",
        }
    }
}

/// CreditRest ladder in milliseconds: [30m, 1h, 2h, 4h, 8h, 24h, 7d]
pub const CREDIT_REST_LADDER_MS: &[i64] = &[
    30 * 60 * 1000,          // 30 min (1,800,000 ms)
    60 * 60 * 1000,          // 1 hour (3,600,000 ms)
    2 * 60 * 60 * 1000,      // 2 hours (7,200,000 ms)
    4 * 60 * 60 * 1000,      // 4 hours (14,400,000 ms)
    8 * 60 * 60 * 1000,      // 8 hours (28,800,000 ms)
    24 * 60 * 60 * 1000,     // 24 hours (86,400,000 ms)
    7 * 24 * 60 * 60 * 1000, // 7 days (604,800,000 ms)
];

pub const OVERLOAD_REST_MS: i64 = 30_000; // 30 seconds
pub const MAX_RATE_REST_MS: i64 = 30 * 60 * 1000; // 30 minutes
pub const BASE_RATE_REST_MS: i64 = 5_000; // 5 seconds

/// Rest state tracking an active circuit-breaker rest on a seat or account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestState {
    pub kind: RestKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub until_ms: i64,
    pub failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RestState {
    pub fn is_active(&self, now_ms: i64) -> bool {
        now_ms < self.until_ms
    }

    pub fn remaining_ms(&self, now_ms: i64) -> i64 {
        (self.until_ms - now_ms).max(0)
    }
}

/// Circuit breaker tracking rest ladders and forbiddenAlike disambiguation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CircuitBreaker {
    #[serde(default)]
    pub rests: HashMap<String, RestState>,
    #[serde(default)]
    pub credit_steps: HashMap<String, usize>,
    #[serde(default)]
    pub recent_error_fingerprints: HashMap<String, Vec<(String, i64)>>,
    #[serde(default)]
    pub known_forbidden_alike: HashSet<String>,
    #[serde(default)]
    pub last_cleared_accounts: Vec<String>,
}

impl CircuitBreaker {
    pub fn error_fingerprint(provider_id: &str, status: u16, error_text: &str) -> String {
        let norm_err = error_text
            .trim()
            .to_ascii_lowercase()
            .chars()
            .take(120)
            .collect::<String>();
        format!("{provider_id}::{status}::{norm_err}")
    }

    pub fn record_upstream_error(
        &mut self,
        seat_or_account: &str,
        provider_id: &str,
        status: u16,
        error_text: &str,
        retry_after_secs: Option<u64>,
        reset_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<Option<RestState>, String> {
        let fp = Self::error_fingerprint(provider_id, status, error_text);

        if self.known_forbidden_alike.contains(&fp) {
            self.last_cleared_accounts = vec![seat_or_account.to_string()];
            return Ok(None);
        }

        let err_lower = error_text.to_ascii_lowercase();
        let inherent_rejection = (status == 400 || status == 403)
            && (err_lower.contains("safety")
                || err_lower.contains("policy")
                || err_lower.contains("prompt")
                || err_lower.contains("content_filter")
                || err_lower.contains("invalid_request")
                || err_lower.contains("unsupported_country")
                || err_lower.contains("context_length")
                || err_lower.contains("maximum context")
                || err_lower.contains("model not found"));

        if inherent_rejection {
            self.known_forbidden_alike.insert(fp);
            self.last_cleared_accounts = vec![seat_or_account.to_string()];
            return Ok(None);
        }

        // Multi-account error disambiguation across identical 403 / 5xx
        if status == 403 || status >= 500 {
            let list = self
                .recent_error_fingerprints
                .entry(fp.clone())
                .or_default();
            list.retain(|(_, ts)| now_ms.saturating_sub(*ts) <= 60_000);
            list.push((seat_or_account.to_string(), now_ms));

            let distinct_accounts: HashSet<String> = list.iter().map(|(a, _)| a.clone()).collect();
            if distinct_accounts.len() >= 2 {
                self.known_forbidden_alike.insert(fp);
                let mut cleared = Vec::new();
                for acct in &distinct_accounts {
                    if let Some(r) = self.rests.get(acct) {
                        if r.status == Some(status) {
                            self.rests.remove(acct);
                            cleared.push(acct.clone());
                        }
                    }
                    cleared.push(acct.clone());
                }
                cleared.sort();
                cleared.dedup();
                self.last_cleared_accounts = cleared;
                return Ok(None);
            }
        }

        let is_transient_per_minute_or_dsq_429 = status == 429
            && reset_at_ms.is_none()
            && (err_lower.contains("resource_exhausted")
                || err_lower.contains("resource exhausted")
                || err_lower.contains("try again later")
                || err_lower.contains("error-code-429")
                || err_lower.contains("per_minute")
                || err_lower.contains("per minute")
                || err_lower.contains("requests_per_minute")
                || err_lower.contains("tokens_per_minute")
                || err_lower.contains("too many requests"));

        let (kind, duration_ms) = if status == 402
            || err_lower.contains("credit")
            || err_lower.contains("insufficient_quota")
            || err_lower.contains("billing")
            || err_lower.contains("balance")
        {
            let step = self
                .credit_steps
                .entry(seat_or_account.to_string())
                .or_insert(0);
            let idx = (*step).min(CREDIT_REST_LADDER_MS.len().saturating_sub(1));
            let dur = CREDIT_REST_LADDER_MS[idx];
            *step = (*step + 1).min(CREDIT_REST_LADDER_MS.len().saturating_sub(1));
            (RestKind::CreditRest, dur)
        } else if (status == 429
            && (err_lower.contains("overload") || err_lower.contains("capacity")))
            || status == 503
            || status == 529
        {
            (RestKind::OverloadRest, OVERLOAD_REST_MS)
        } else if !is_transient_per_minute_or_dsq_429
            && (reset_at_ms.is_some()
                || err_lower.contains("quota")
                || err_lower.contains("usage_limit")
                || err_lower.contains("usage limit"))
        {
            let dur = reset_at_ms
                .map(|r| (r - now_ms).max(1000))
                .or_else(|| retry_after_secs.map(|s| (s as i64).saturating_mul(1000).max(1000)))
                .unwrap_or(3600 * 1000);
            (RestKind::QuotaRest, dur)
        } else if status == 429
            || err_lower.contains("rate_limit")
            || err_lower.contains("rate limit")
        {
            let current_failures = self
                .rests
                .get(seat_or_account)
                .map(|r| r.failures)
                .unwrap_or(0);
            let shift = current_failures.min(9);
            let exp_dur = (BASE_RATE_REST_MS.saturating_mul(1i64 << shift)).min(MAX_RATE_REST_MS);
            let dur = if let Some(secs) = retry_after_secs {
                ((secs as i64) * 1000).max(exp_dur).min(MAX_RATE_REST_MS)
            } else {
                exp_dur
            };
            (RestKind::RateRest, dur)
        } else {
            let current_failures = self
                .rests
                .get(seat_or_account)
                .map(|r| r.failures)
                .unwrap_or(0);
            let dur = (5_000i64.saturating_mul(1i64 << current_failures.min(6))).min(300_000);
            (RestKind::RateRest, dur)
        };

        let failures = self
            .rests
            .get(seat_or_account)
            .map(|r| r.failures + 1)
            .unwrap_or(1);

        let rest_state = RestState {
            kind,
            status: Some(status),
            until_ms: now_ms.saturating_add(duration_ms),
            failures,
            error: Some(error_text.to_string()),
        };

        self.rests
            .insert(seat_or_account.to_string(), rest_state.clone());
        self.last_cleared_accounts.clear();
        Ok(Some(rest_state))
    }

    pub fn is_in_rest(&self, seat_or_account: &str, now_ms: i64) -> bool {
        self.rests
            .get(seat_or_account)
            .is_some_and(|r| r.is_active(now_ms))
    }

    pub fn record_success(&mut self, seat_or_account: &str) {
        self.rests.remove(seat_or_account);
        self.credit_steps.remove(seat_or_account);
        self.last_cleared_accounts = vec![seat_or_account.to_string()];
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAffinityEntry {
    pub target: String,
    pub expires_at_ms: i64,
}

/// Trace record explaining why the router chose a particular target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDecisionTrace {
    pub timestamp_ms: i64,
    pub requested_model: String,
    pub resolved_provider_id: String,
    pub resolved_model: String,
    pub strategy: RoutingStrategy,
    pub reason: String,
    pub candidates_considered: usize,
    #[serde(default)]
    pub masking_hits: usize,
}

/// Active seat cooldown diagnostic surfaced when primary seats are skipped during routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSeatCooldownDetail {
    pub until_ms: i64,
    pub is_transient: bool,
    pub kind: Option<RestKind>,
    pub status: Option<u16>,
    pub last_error: Option<String>,
}

/// Mutable routing state holding seat decay counters, rotation cursors, affinity, and trace ring buffer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RouteRuntimeMetrics {
    #[serde(default)]
    pub seats: HashMap<String, RouteSeatMetrics>,
    #[serde(default)]
    pub rotate_cursor: HashMap<String, usize>,
    #[serde(default)]
    pub drain_pinned: HashMap<String, String>,
    #[serde(default)]
    pub session_affinity: HashMap<String, SessionAffinityEntry>,
    #[serde(default)]
    pub traces: VecDeque<RouteDecisionTrace>,
    #[serde(default)]
    pub circuit_breaker: CircuitBreaker,
}

const MAX_TRACE_RING: usize = 64;

impl RouteRuntimeMetrics {
    pub fn record_usage(
        &mut self,
        seat_key: &str,
        tokens: u64,
        latency_ms: Option<u64>,
        now_ms: i64,
    ) {
        self.seats
            .entry(seat_key.to_string())
            .or_default()
            .record_usage(tokens, latency_ms, now_ms);
        self.circuit_breaker.record_success(seat_key);
    }

    pub fn record_metrics(
        &mut self,
        seat_key: &str,
        tokens: u64,
        latency_ms: Option<u64>,
        ttft_ms: Option<u64>,
        tps: Option<f64>,
        now_ms: i64,
    ) {
        self.seats
            .entry(seat_key.to_string())
            .or_default()
            .record_metrics(tokens, latency_ms, ttft_ms, tps, now_ms);
        self.circuit_breaker.record_success(seat_key);
    }

    pub fn record_failure(
        &mut self,
        seat_key: &str,
        status: Option<u16>,
        retry_after_secs: Option<u64>,
        now_ms: i64,
    ) {
        self.seats
            .entry(seat_key.to_string())
            .or_default()
            .record_failure(status, retry_after_secs, now_ms);
    }

    pub fn record_failure_disambiguated(
        &mut self,
        seat_key: &str,
        provider_id: &str,
        status: u16,
        error_text: &str,
        retry_after_secs: Option<u64>,
        reset_at_ms: Option<i64>,
        now_ms: i64,
    ) -> bool {
        match self.circuit_breaker.record_upstream_error(
            seat_key,
            provider_id,
            status,
            error_text,
            retry_after_secs,
            reset_at_ms,
            now_ms,
        ) {
            Ok(Some(rest)) => {
                let seat = self.seats.entry(seat_key.to_string()).or_default();
                seat.consecutive_failures = rest.failures;
                seat.last_status = rest.status;
                seat.cooldown_until_ms = rest.until_ms;
                true
            }
            Ok(None) => {
                // When record_upstream_error returns Ok(None) (request-level rejection or
                // multi-account identical error unwinding) or unwinds rests, synchronize self.seats:
                // For any seat that is no longer in self.circuit_breaker.rests (or for all accounts
                // whose rest was cleared), reset seat.cooldown_until_ms = 0 and seat.consecutive_failures = 0.
                for acct in &self.circuit_breaker.last_cleared_accounts {
                    if let Some(seat) = self.seats.get_mut(acct) {
                        seat.cooldown_until_ms = 0;
                        seat.consecutive_failures = 0;
                    }
                }
                if let Some(seat) = self.seats.get_mut(seat_key) {
                    seat.cooldown_until_ms = 0;
                    seat.consecutive_failures = 0;
                }
                false
            }
            Err(_) => false,
        }
    }

    pub fn active_cooldown_detail(
        &self,
        seat_key: &str,
        now_ms: i64,
    ) -> Option<ActiveSeatCooldownDetail> {
        let mut until_ms: Option<i64> = None;
        let mut is_transient = true;
        let mut kind: Option<RestKind> = None;
        let mut status: Option<u16> = None;
        let mut last_error: Option<String> = None;
        if let Some(seat) = self.seats.get(seat_key)
            && seat.is_in_cooldown(now_ms)
        {
            until_ms = Some(seat.cooldown_until_ms);
            status = seat.last_status;
        }
        if let Some(rest) = self.circuit_breaker.rests.get(seat_key)
            && rest.is_active(now_ms)
        {
            until_ms = Some(until_ms.map_or(rest.until_ms, |u| u.max(rest.until_ms)));
            is_transient = matches!(rest.kind, RestKind::RateRest | RestKind::OverloadRest);
            kind = Some(rest.kind);
            if rest.status.is_some() {
                status = rest.status;
            }
            if let Some(ref err) = rest.error
                && !err.trim().is_empty()
            {
                last_error = Some(err.clone());
            }
        }
        until_ms.map(|u| ActiveSeatCooldownDetail {
            until_ms: u,
            is_transient,
            kind,
            status,
            last_error,
        })
    }

    pub fn active_cooldown_info(&self, seat_key: &str, now_ms: i64) -> Option<(i64, bool)> {
        self.active_cooldown_detail(seat_key, now_ms)
            .map(|d| (d.until_ms, d.is_transient))
    }

    pub fn cap_transient_seat_cooldown(&mut self, seat_key: &str, max_until_ms: i64) {
        if let Some(rest) = self.circuit_breaker.rests.get_mut(seat_key)
            && matches!(rest.kind, RestKind::RateRest | RestKind::OverloadRest)
            && rest.until_ms > max_until_ms
        {
            rest.until_ms = max_until_ms;
        }
        if let Some(seat) = self.seats.get_mut(seat_key)
            && seat.cooldown_until_ms > max_until_ms
        {
            seat.cooldown_until_ms = max_until_ms;
        }
    }

    pub fn clear_seat_cooldown(&mut self, seat_key: &str) {
        self.circuit_breaker.rests.remove(seat_key);
        if let Some(seat) = self.seats.get_mut(seat_key) {
            seat.cooldown_until_ms = 0;
            seat.consecutive_failures = 0;
        }
    }

    pub fn push_trace(&mut self, trace: RouteDecisionTrace) {
        if self.traces.len() >= MAX_TRACE_RING {
            self.traces.pop_front();
        }
        self.traces.push_back(trace);
    }
}

/// Classified intent tier used for optional fast/deep split routing inside a `RoutingGroup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentTier {
    Fast,
    Standard,
    Deep,
}

mod part_2;
pub use part_2::*;
