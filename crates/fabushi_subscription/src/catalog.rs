use std::collections::BTreeMap;

use gpui_telegram_proto::{
    BillingPlanId, HostedModelDescriptor, OpenCodeTokenBreakdown, PlanCatalogEntry,
};
use serde::{Deserialize, Serialize};

use crate::error::SubscriptionError;

/// One US dollar expressed in micro-dollars (`$1.00 = 1_000_000`).
pub const MICROS_PER_USD: i64 = 1_000_000;
/// Pass-through Stripe/credit processing fee percentage in basis points (`4.6% = 460 bps`).
pub const TOPUP_FEE_BPS: u32 = 460;
/// Pass-through Stripe/credit fixed processing fee in micro-dollars (`$0.31 = 310_000`).
pub const TOPUP_FEE_FIXED_MICROS: i64 = 310_000;
/// Environment variable for optional JSON dynamic catalog overrides.
pub const ENV_MODEL_CATALOG_OVERRIDE_JSON: &str = "FABUSHI_MODEL_CATALOG_OVERRIDE_JSON";

/// Pricing override applied when prompt context exceeds `threshold_tokens` (e.g., 200K or 272K).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LongContextTier {
    pub threshold_tokens: u64,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    pub cache_read_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_1h_per_million_micros: i64,
}

/// Optional workspace-negotiated BYOK or custom model pricing override (per 1M tokens in USD micros).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCostOverride {
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    pub cache_read_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_1h_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<LongContextTier>,
}

/// Full pricing and Go-allowance metadata for a curated model in the Fabushi catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPricingEntry {
    pub model_id: String,
    pub vendor: String,
    pub display_name: String,
    #[serde(default)]
    pub is_free: bool,
    #[serde(default)]
    pub included_in_go: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_monthly_cap_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_plus_monthly_cap_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_team_monthly_cap_micros: Option<i64>,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    pub cache_read_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    pub cache_write_1h_per_million_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<LongContextTier>,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
}

fn default_context_window() -> u64 {
    128_000
}

impl ModelPricingEntry {
    /// Returns the monthly USD cap in micro-dollars for a given Go subscription tier.
    pub fn monthly_cap_for_plan(&self, plan: BillingPlanId) -> Option<i64> {
        match plan {
            BillingPlanId::Go => self.go_monthly_cap_micros,
            BillingPlanId::GoPlus => self.go_plus_monthly_cap_micros,
            BillingPlanId::GoTeam => self.go_team_monthly_cap_micros,
            BillingPlanId::Free | BillingPlanId::Credits => None,
        }
    }

    /// Returns the canonical billing tier label (`"free"`, `"go"`, or `"frontier"`).
    pub const fn tier_label(&self) -> &'static str {
        if self.is_free {
            "free"
        } else if self.included_in_go {
            "go"
        } else {
            "frontier"
        }
    }

    /// Projects this pricing entry into a protocol [`HostedModelDescriptor`] with runtime
    /// `available` routing status for `/api/v1/inference/models` and client model pickers.
    pub fn to_hosted_descriptor(&self, available: bool) -> HostedModelDescriptor {
        HostedModelDescriptor {
            model_id: self.model_id.clone(),
            vendor: self.vendor.clone(),
            display_name: self.display_name.clone(),
            tier: self.tier_label().to_string(),
            is_free: self.is_free,
            included_in_go: self.included_in_go,
            available,
            input_per_million_micros: self.input_per_million_micros,
            output_per_million_micros: self.output_per_million_micros,
            go_monthly_cap_micros: self.go_monthly_cap_micros,
            context_window: self.context_window,
        }
    }
}

/// Dynamic catalog overlay allowing operators or clients to upsert models, hide deprecated entries,
/// or register extra model aliases without recompiling.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogOverride {
    #[serde(default)]
    pub upsert_models: Vec<ModelPricingEntry>,
    #[serde(default)]
    pub hidden_models: Vec<String>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

impl CatalogOverride {
    /// Parses a [`CatalogOverride`] from a JSON string.
    pub fn from_json(raw: &str) -> Result<Self, SubscriptionError> {
        serde_json::from_str(raw).map_err(|e| {
            SubscriptionError::InvalidInput(format!("invalid catalog override JSON: {e}"))
        })
    }

    /// Loads [`CatalogOverride`] from `FABUSHI_MODEL_CATALOG_OVERRIDE_JSON` if set and valid.
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var(ENV_MODEL_CATALOG_OVERRIDE_JSON).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Self::from_json(trimmed).ok()
    }
}

#[allow(clippy::too_many_arguments)]
fn plan(
    plan_id: BillingPlanId,
    name: &str,
    monthly_usd: i64,
    monthly_cny_fen: i64,
    min_seats: u32,
    per_seat: bool,
    extra_usage_default: bool,
    features: &[&str],
    included_models: Vec<String>,
    fee: (u32, i64),
) -> PlanCatalogEntry {
    PlanCatalogEntry {
        plan_id,
        name: name.to_string(),
        monthly_usd_micros: monthly_usd * MICROS_PER_USD,
        monthly_cny_fen,
        min_seats,
        per_seat,
        extra_usage_default,
        features: features.iter().map(|s| (*s).to_string()).collect(),
        included_models,
        processing_fee_bps: fee.0,
        processing_fee_fixed_micros: fee.1,
    }
}

/// Returns all 5 Fabushi subscription & credit plan catalog entries.
pub fn plan_catalog() -> Vec<PlanCatalogEntry> {
    let models = model_catalog();
    let collect = |pred: fn(&ModelPricingEntry) -> bool| -> Vec<String> {
        models
            .iter()
            .filter(|m| pred(m))
            .map(|m| m.model_id.clone())
            .collect()
    };
    let free_models = collect(|m| m.is_free);
    let go_models = collect(|m| m.included_in_go);
    let all_models = collect(|_| true);

    vec![
        plan(
            BillingPlanId::Free,
            "Fabushi Free",
            0,
            0,
            1,
            false,
            false,
            &[
                "Zero-config curated free coding models",
                "Client-attested daily fair-use allowance",
                "Bring your own linked subscriptions (ChatGPT, Copilot, Claude, Google)",
            ],
            free_models,
            (0, 0),
        ),
        plan(
            BillingPlanId::Go,
            "Fabushi Go",
            10,
            6_800,
            1,
            false,
            false,
            &[
                "Shared normalized monthly allowance across curated coding models",
                "5-hour rolling (20%), weekly (50%), and monthly (100%) allowance windows",
                "Optional Extra Usage overflow to prepaid workspace credits",
            ],
            go_models.clone(),
            (0, 0),
        ),
        plan(
            BillingPlanId::GoPlus,
            "Fabushi Go Plus",
            40,
            26_800,
            1,
            false,
            false,
            &[
                "4x higher per-model monthly dollar allowances over Go",
                "Priority inference routing and hosted web search",
                "Optional Extra Usage overflow and Pay-with-Credit grace renewals",
            ],
            go_models.clone(),
            (0, 0),
        ),
        plan(
            BillingPlanId::GoTeam,
            "Fabushi Go Teams",
            20,
            13_800,
            2,
            true,
            true,
            &[
                "2-seat minimum; every member gets +$5/mo higher cap per model than Go",
                "Extra Usage overflow enabled by default",
                "Workspace budgets, scoped service-account API keys, and shared BYOK providers",
            ],
            go_models,
            (0, 0),
        ),
        plan(
            BillingPlanId::Credits,
            "Pay-As-You-Go Credits",
            0,
            0,
            1,
            false,
            true,
            &[
                "Full frontier and open model catalog billed per 1M tokens",
                "Transparent 4.6% + $0.31 pass-through card processing fee",
                "Zero-negative-balance enforcement with optional auto-recharge",
            ],
            all_models,
            (TOPUP_FEE_BPS, TOPUP_FEE_FIXED_MICROS),
        ),
    ]
}

/// Looks up a single plan entry by [`BillingPlanId`].
pub fn plan_entry(plan_id: BillingPlanId) -> PlanCatalogEntry {
    plan_catalog()
        .into_iter()
        .find(|entry| entry.plan_id == plan_id)
        .unwrap_or_else(|| unreachable!("all BillingPlanId variants exist in plan_catalog"))
}

/// Computes the monthly USD subscription charge in micro-dollars for `plan_id` and `seat_count`.
pub fn subscription_price_usd_micros(
    plan_id: BillingPlanId,
    seat_count: u32,
) -> Result<i64, SubscriptionError> {
    let entry = plan_entry(plan_id);
    if seat_count < entry.min_seats {
        return Err(SubscriptionError::InvalidInput(format!(
            "plan `{plan_id}` requires at least {} seat(s), got {seat_count}",
            entry.min_seats
        )));
    }
    let seats = if entry.per_seat {
        i64::from(seat_count)
    } else {
        1
    };
    entry
        .monthly_usd_micros
        .checked_mul(seats)
        .ok_or_else(|| SubscriptionError::MathOverflow("subscription price overflow".to_string()))
}

#[allow(clippy::too_many_arguments)]
fn model(
    model_id: &str,
    vendor: &str,
    display_name: &str,
    go_cap_usd: Option<i64>,
    rates: (i64, i64, Option<i64>, i64, i64, i64),
    long_context: Option<LongContextTier>,
    context_window: u64,
) -> ModelPricingEntry {
    let m = MICROS_PER_USD;
    let is_free = go_cap_usd.is_none() && rates.0 == 0 && rates.1 == 0;
    ModelPricingEntry {
        model_id: model_id.to_string(),
        vendor: vendor.to_string(),
        display_name: display_name.to_string(),
        is_free,
        included_in_go: go_cap_usd.is_some(),
        go_monthly_cap_micros: go_cap_usd.map(|c| c * m),
        go_plus_monthly_cap_micros: go_cap_usd.map(|c| c * 4 * m),
        go_team_monthly_cap_micros: go_cap_usd.map(|c| (c + 5) * m),
        input_per_million_micros: rates.0,
        output_per_million_micros: rates.1,
        reasoning_per_million_micros: rates.2,
        cache_read_per_million_micros: rates.3,
        cache_write_5m_per_million_micros: rates.4,
        cache_write_1h_per_million_micros: rates.5,
        long_context,
        context_window,
    }
}

fn lc(
    threshold_tokens: u64,
    input: i64,
    output: i64,
    reasoning: Option<i64>,
    cache_read: i64,
    cache_write_5m: i64,
    cache_write_1h: i64,
) -> Option<LongContextTier> {
    Some(LongContextTier {
        threshold_tokens,
        input_per_million_micros: input,
        output_per_million_micros: output,
        reasoning_per_million_micros: reasoning,
        cache_read_per_million_micros: cache_read,
        cache_write_5m_per_million_micros: cache_write_5m,
        cache_write_1h_per_million_micros: cache_write_1h,
    })
}

/// Returns the complete curated Fabushi model pricing catalog across Free, Go, and Frontier tiers.
pub fn model_catalog() -> Vec<ModelPricingEntry> {
    let m = MICROS_PER_USD;
    let free_rates = (0, 0, Some(0), 0, 0, 0);
    vec![
        // --- Curated Free Tier Models ---
        model("fabushi-free-coder", "fabushi", "Fabushi Free Coder", None, free_rates, None, 128_000),
        model("fabushi/free-fast", "fabushi", "Fabushi Free Fast", None, free_rates, None, 128_000),
        model("deepseek-v4.1-flash-free", "deepseek", "DeepSeek V4.1 Flash Free", None, free_rates, None, 128_000),
        model("mimo-v2.6-flash-free", "xiaomi", "MiMo V2.6 Flash Free", None, free_rates, None, 128_000),
        model("big-pickle", "fabushi", "Big Pickle", None, free_rates, None, 128_000),
        // --- Curated Go Subscription Pool Models (GoPlus = 4x Go, GoTeam = Go + $5/mo) ---
        model("deepseek-v3.2", "deepseek", "DeepSeek V3.2", Some(15), (280_000, 1_100_000, None, 28_000, 280_000, 350_000), None, 128_000),
        model("deepseek-chat", "deepseek", "DeepSeek Chat", Some(15), (280_000, 1_100_000, None, 28_000, 280_000, 350_000), None, 128_000),
        model("deepseek-r1", "deepseek", "DeepSeek R1", Some(15), (550_000, 2_190_000, Some(2_190_000), 140_000, 550_000, 700_000), None, 128_000),
        model("qwen3-coder-plus", "qwen", "Qwen3 Coder Plus", Some(15), (400_000, 1_600_000, None, 40_000, 400_000, 500_000), None, 262_144),
        model("glm-4.5", "zhipu", "GLM-4.5", Some(15), (600_000, 2_200_000, None, 110_000, 600_000, 750_000), None, 128_000),
        model("kimi-k2", "moonshot", "Kimi K2", Some(15), (600_000, 2_500_000, None, 150_000, 600_000, 750_000), None, 128_000),
        model("minimax-m1", "minimax", "MiniMax M1", Some(15), (400_000, 2_200_000, Some(2_200_000), 80_000, 400_000, 500_000), None, 1_000_000),
        model("claude-haiku-4.5", "anthropic", "Claude Haiku 4.5", Some(12), (m, 5 * m, None, 100_000, 1_250_000, 2 * m), None, 200_000),
        model("gemini-2.5-flash", "google", "Gemini 2.5 Flash", Some(15), (300_000, 2_500_000, Some(3_500_000), 75_000, 300_000, 450_000), lc(200_000, 600_000, 5 * m, Some(7 * m), 150_000, 600_000, 900_000), 1_048_576),
        // Non-discounted Go caps ($10 / $40 / $15) for decision & embedding models
        model("text-embedding-3-large", "openai", "Text Embedding 3 Large", Some(10), (130_000, 0, Some(0), 0, 0, 0), None, 8_191),
        model("system-one-decision", "fabushi", "System One Decision", Some(10), (500_000, 1_500_000, None, 125_000, 500_000, 625_000), None, 128_000),
        // --- Frontier Models (Pay-As-You-Go Credits & Workspace BYOK) ---
        model("gpt-5", "openai", "GPT-5", None, (1_250_000, 10 * m, Some(10 * m), 125_000, 1_250_000, 1_500_000), lc(272_000, 2_500_000, 15 * m, Some(15 * m), 250_000, 2_500_000, 3 * m), 400_000),
        model("gpt-5.4", "openai", "GPT-5.4", None, (2_500_000, 15 * m, Some(15 * m), 250_000, 2_500_000, 3 * m), lc(272_000, 5 * m, 22_500_000, Some(22_500_000), 500_000, 5 * m, 6 * m), 1_050_000),
        model("gpt-4.1", "openai", "GPT-4.1", None, (2 * m, 8 * m, None, 500_000, 2 * m, 2_500_000), None, 1_047_576),
        model("o3", "openai", "OpenAI o3", None, (2 * m, 8 * m, Some(8 * m), 500_000, 2 * m, 2_500_000), None, 200_000),
        model("claude-opus-4.5", "anthropic", "Claude Opus 4.5", None, (15 * m, 75 * m, Some(75 * m), 1_500_000, 18_750_000, 30 * m), lc(200_000, 30 * m, 112_500_000, Some(112_500_000), 3 * m, 37_500_000, 60 * m), 200_000),
        model("claude-sonnet-4.5", "anthropic", "Claude Sonnet 4.5", None, (3 * m, 15 * m, Some(15 * m), 300_000, 3_750_000, 6 * m), lc(200_000, 6 * m, 22_500_000, Some(22_500_000), 600_000, 7_500_000, 12 * m), 200_000),
        model("claude-sonnet-4-6", "anthropic", "Claude Sonnet 4.6", None, (3 * m, 15 * m, Some(15 * m), 300_000, 3_750_000, 6 * m), lc(200_000, 6 * m, 22_500_000, Some(22_500_000), 600_000, 7_500_000, 12 * m), 1_000_000),
        model("gemini-2.5-pro", "google", "Gemini 2.5 Pro", None, (1_250_000, 10 * m, Some(10 * m), 312_500, 1_250_000, 2 * m), lc(200_000, 2_500_000, 15 * m, Some(15 * m), 625_000, 2_500_000, 4 * m), 1_048_576),
        model("grok-3", "xai", "Grok 3", None, (3 * m, 15 * m, Some(15 * m), 750_000, 3 * m, 4 * m), None, 131_072),
    ]
}

/// Returns the built-in catalog merged with an optional dynamic [`CatalogOverride`].
pub fn model_catalog_with_override(overlay: Option<&CatalogOverride>) -> Vec<ModelPricingEntry> {
    let mut list = model_catalog();
    let Some(ov) = overlay else {
        return list;
    };
    if !ov.hidden_models.is_empty() {
        list.retain(|entry| {
            !ov.hidden_models
                .iter()
                .any(|h| h.trim().eq_ignore_ascii_case(&entry.model_id))
        });
    }
    for custom in &ov.upsert_models {
        if let Some(existing) = list
            .iter_mut()
            .find(|e| e.model_id.eq_ignore_ascii_case(&custom.model_id))
        {
            *existing = custom.clone();
        } else {
            list.push(custom.clone());
        }
    }
    list
}

/// Resolves built-in model spelling aliases to their canonical catalog `model_id`.
pub fn builtin_model_alias(model_id: &str) -> Option<&'static str> {
    match model_id.trim().to_ascii_lowercase().as_str() {
        "free-fast" | "fabushi-free-fast" => Some("fabushi/free-fast"),
        "claude-sonnet-4.6" => Some("claude-sonnet-4-6"),
        "claude-sonnet-4-5" => Some("claude-sonnet-4.5"),
        "claude-opus-4-5" => Some("claude-opus-4.5"),
        "claude-haiku-4-5" => Some("claude-haiku-4.5"),
        "deepseek-reasoner" => Some("deepseek-r1"),
        "deepseek-v3" => Some("deepseek-v3.2"),
        _ => None,
    }
}

/// Normalizes a provider-prefixed or aliased model id and looks it up with an optional overlay.
pub fn lookup_model_with_override(
    model_id: &str,
    overlay: Option<&CatalogOverride>,
) -> Option<ModelPricingEntry> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .split_once('/')
        .map_or(trimmed, |(_, suffix)| suffix.trim());
    let catalog = model_catalog_with_override(overlay);

    if let Some(found) = catalog.iter().find(|entry| {
        entry.model_id.eq_ignore_ascii_case(trimmed)
            || entry.model_id.eq_ignore_ascii_case(stripped)
    }) {
        return Some(found.clone());
    }

    if let Some(ov) = overlay {
        for (alias, target) in &ov.aliases {
            if alias.trim().eq_ignore_ascii_case(trimmed)
                || alias.trim().eq_ignore_ascii_case(stripped)
            {
                if let Some(found) = catalog
                    .iter()
                    .find(|entry| entry.model_id.eq_ignore_ascii_case(target.trim()))
                {
                    return Some(found.clone());
                }
            }
        }
    }

    let alias_target = builtin_model_alias(trimmed).or_else(|| builtin_model_alias(stripped))?;
    catalog
        .into_iter()
        .find(|entry| entry.model_id.eq_ignore_ascii_case(alias_target))
}

/// Normalizes a provider-prefixed or aliased model id (e.g. `openai/gpt-5` -> `gpt-5`) and looks it up.
pub fn lookup_model(model_id: &str) -> Option<ModelPricingEntry> {
    lookup_model_with_override(model_id, None)
}

/// Returns the canonical catalog `model_id` for a direct id, vendor-prefixed id, or known alias.
pub fn canonical_model_id(model_id: &str) -> Option<String> {
    lookup_model(model_id).map(|m| m.model_id)
}

/// Returns `true` if `model_id` matches a curated catalog model or known alias.
pub fn is_alias_or_supported(model_id: &str) -> bool {
    lookup_model(model_id).is_some()
}

/// Returns `true` if `model_id` matches a catalog model or alias under an optional overlay.
pub fn is_alias_or_supported_with_override(
    model_id: &str,
    overlay: Option<&CatalogOverride>,
) -> bool {
    lookup_model_with_override(model_id, overlay).is_some()
}

/// Returns the canonical billing tier label (`"free"`, `"go"`, or `"frontier"`) for `model_id`.
pub fn tier_label(model_id: &str) -> Option<&'static str> {
    lookup_model(model_id).map(|m| m.tier_label())
}

/// Returns the Go monthly USD allowance cap in micro-dollars for `model_id` on `plan`.
pub fn model_go_monthly_cap_micros(model_id: &str, plan: BillingPlanId) -> Option<i64> {
    lookup_model(model_id)?.monthly_cap_for_plan(plan)
}

/// Calculates the transparent `4.6% + $0.31` pass-through top-up processing fee in micro-dollars.
///
/// Example: `$50.00` (`50_000_000` micros) -> `2_610_000` micros (`$2.61` fee, `$52.61` total).
pub fn calculate_topup_fee_micros(amount_micros: i64) -> Result<i64, SubscriptionError> {
    if amount_micros <= 0 {
        return Err(SubscriptionError::InvalidInput(
            "top-up amount must be positive".to_string(),
        ));
    }
    let amt = i128::from(amount_micros);
    let pct_fee = (amt * i128::from(TOPUP_FEE_BPS) + 5_000) / 10_000;
    let total_fee = pct_fee + i128::from(TOPUP_FEE_FIXED_MICROS);
    i64::try_from(total_fee)
        .map_err(|_| SubscriptionError::MathOverflow("top-up fee overflow".to_string()))
}

struct EffectiveRates {
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cache_write_5m: i64,
    cache_write_1h: i64,
}

impl EffectiveRates {
    fn from_parts(
        input: i64,
        output: i64,
        reasoning: Option<i64>,
        cache_read: i64,
        cache_write_5m: i64,
        cache_write_1h: i64,
    ) -> Self {
        Self {
            input,
            output,
            reasoning: reasoning.unwrap_or(output),
            cache_read,
            cache_write_5m,
            cache_write_1h,
        }
    }

    fn with_long_context(self, lc: Option<&LongContextTier>, prompt_tokens: u64) -> Self {
        match lc {
            Some(t) if prompt_tokens > t.threshold_tokens => Self::from_parts(
                t.input_per_million_micros,
                t.output_per_million_micros,
                t.reasoning_per_million_micros,
                t.cache_read_per_million_micros,
                t.cache_write_5m_per_million_micros,
                t.cache_write_1h_per_million_micros,
            ),
            _ => self,
        }
    }
}

fn cost_from_rates(tokens: &OpenCodeTokenBreakdown, rates: &EffectiveRates) -> i64 {
    let pairs = [
        (tokens.input, rates.input),
        (tokens.output, rates.output),
        (tokens.reasoning, rates.reasoning),
        (tokens.cache_read, rates.cache_read),
        (tokens.cache_write_5m, rates.cache_write_5m),
        (tokens.cache_write_1h, rates.cache_write_1h),
    ];
    let scaled = pairs.into_iter().fold(0u128, |acc, (tok, rate)| {
        acc.saturating_add(u128::from(tok) * u128::from(rate.max(0) as u64))
    });
    if scaled == 0 {
        return 0;
    }
    i64::try_from(scaled.div_ceil(1_000_000)).unwrap_or(i64::MAX)
}

/// Computes per-request list cost in USD micro-dollars and whether the price was estimated.
///
/// Supports full 6-bucket token pricing (`input`, `output`, `reasoning`, `cache_read`,
/// `cache_write_5m`, `cache_write_1h`), long-context threshold overrides (`>200K` / `>272K`),
/// and custom workspace BYOK cost overrides.
pub fn calculate_token_cost_micros(
    model_id: &str,
    tokens: &OpenCodeTokenBreakdown,
    custom_override: Option<&ModelCostOverride>,
) -> (i64, bool) {
    let prompt_tokens = tokens
        .input
        .saturating_add(tokens.cache_read)
        .saturating_add(tokens.cache_write_5m)
        .saturating_add(tokens.cache_write_1h);

    if let Some(ov) = custom_override {
        let rates = EffectiveRates::from_parts(
            ov.input_per_million_micros,
            ov.output_per_million_micros,
            ov.reasoning_per_million_micros,
            ov.cache_read_per_million_micros,
            ov.cache_write_5m_per_million_micros,
            ov.cache_write_1h_per_million_micros,
        )
        .with_long_context(ov.long_context.as_ref(), prompt_tokens);
        return (cost_from_rates(tokens, &rates), false);
    }

    if let Some(e) = lookup_model(model_id) {
        if e.is_free {
            return (0, false);
        }
        let rates = EffectiveRates::from_parts(
            e.input_per_million_micros,
            e.output_per_million_micros,
            e.reasoning_per_million_micros,
            e.cache_read_per_million_micros,
            e.cache_write_5m_per_million_micros,
            e.cache_write_1h_per_million_micros,
        )
        .with_long_context(e.long_context.as_ref(), prompt_tokens);
        return (cost_from_rates(tokens, &rates), false);
    }

    let fallback = EffectiveRates::from_parts(
        3 * MICROS_PER_USD,
        15 * MICROS_PER_USD,
        Some(15 * MICROS_PER_USD),
        300_000,
        3_750_000,
        6 * MICROS_PER_USD,
    );
    (cost_from_rates(tokens, &fallback), true)
}
