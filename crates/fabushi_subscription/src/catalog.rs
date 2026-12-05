use gpui_telegram_proto::{BillingPlanId, OpenCodeTokenBreakdown, PlanCatalogEntry};

use crate::error::SubscriptionError;

/// One US dollar expressed in micro-dollars (`$1.00 = 1_000_000`).
pub const MICROS_PER_USD: i64 = 1_000_000;
/// Pass-through Stripe/credit processing fee percentage in basis points (`4.6% = 460 bps`).
pub const TOPUP_FEE_BPS: u32 = 460;
/// Pass-through Stripe/credit fixed processing fee in micro-dollars (`$0.31 = 310_000`).
pub const TOPUP_FEE_FIXED_MICROS: i64 = 310_000;

/// Pricing override applied when prompt context exceeds `threshold_tokens` (e.g., 200K or 272K).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongContextTier {
    pub threshold_tokens: u64,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    pub reasoning_per_million_micros: Option<i64>,
    pub cache_read_per_million_micros: i64,
    pub cache_write_5m_per_million_micros: i64,
    pub cache_write_1h_per_million_micros: i64,
}

/// Optional workspace-negotiated BYOK or custom model pricing override (per 1M tokens in USD micros).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCostOverride {
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    pub reasoning_per_million_micros: Option<i64>,
    pub cache_read_per_million_micros: i64,
    pub cache_write_5m_per_million_micros: i64,
    pub cache_write_1h_per_million_micros: i64,
    pub long_context: Option<LongContextTier>,
}

/// Full pricing and Go-allowance metadata for a curated model in the Fabushi catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPricingEntry {
    pub model_id: String,
    pub vendor: String,
    pub display_name: String,
    pub is_free: bool,
    pub included_in_go: bool,
    pub go_monthly_cap_micros: Option<i64>,
    pub go_plus_monthly_cap_micros: Option<i64>,
    pub go_team_monthly_cap_micros: Option<i64>,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    pub reasoning_per_million_micros: Option<i64>,
    pub cache_read_per_million_micros: i64,
    pub cache_write_5m_per_million_micros: i64,
    pub cache_write_1h_per_million_micros: i64,
    pub long_context: Option<LongContextTier>,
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
}

/// Returns all 5 Fabushi subscription & credit plan catalog entries.
pub fn plan_catalog() -> Vec<PlanCatalogEntry> {
    let models = model_catalog();
    let free_models: Vec<String> = models
        .iter()
        .filter(|m| m.is_free)
        .map(|m| m.model_id.clone())
        .collect();
    let go_models: Vec<String> = models
        .iter()
        .filter(|m| m.included_in_go)
        .map(|m| m.model_id.clone())
        .collect();
    let all_models: Vec<String> = models.iter().map(|m| m.model_id.clone()).collect();

    vec![
        PlanCatalogEntry {
            plan_id: BillingPlanId::Free,
            name: "Fabushi Free".to_string(),
            monthly_usd_micros: 0,
            monthly_cny_fen: 0,
            min_seats: 1,
            per_seat: false,
            extra_usage_default: false,
            features: vec![
                "Zero-config curated free coding models".to_string(),
                "Client-attested daily fair-use allowance".to_string(),
                "Bring your own linked subscriptions (ChatGPT, Copilot, Claude, Google)"
                    .to_string(),
            ],
            included_models: free_models,
            processing_fee_bps: 0,
            processing_fee_fixed_micros: 0,
        },
        PlanCatalogEntry {
            plan_id: BillingPlanId::Go,
            name: "Fabushi Go".to_string(),
            monthly_usd_micros: 10 * MICROS_PER_USD,
            monthly_cny_fen: 6_800,
            min_seats: 1,
            per_seat: false,
            extra_usage_default: false,
            features: vec![
                "Shared normalized monthly allowance across curated coding models".to_string(),
                "5-hour rolling (20%), weekly (50%), and monthly (100%) allowance windows"
                    .to_string(),
                "Optional Extra Usage overflow to prepaid workspace credits".to_string(),
            ],
            included_models: go_models.clone(),
            processing_fee_bps: 0,
            processing_fee_fixed_micros: 0,
        },
        PlanCatalogEntry {
            plan_id: BillingPlanId::GoPlus,
            name: "Fabushi Go Plus".to_string(),
            monthly_usd_micros: 40 * MICROS_PER_USD,
            monthly_cny_fen: 26_800,
            min_seats: 1,
            per_seat: false,
            extra_usage_default: false,
            features: vec![
                "4x higher per-model monthly dollar allowances over Go".to_string(),
                "Priority inference routing and hosted web search".to_string(),
                "Optional Extra Usage overflow and Pay-with-Credit grace renewals".to_string(),
            ],
            included_models: go_models.clone(),
            processing_fee_bps: 0,
            processing_fee_fixed_micros: 0,
        },
        PlanCatalogEntry {
            plan_id: BillingPlanId::GoTeam,
            name: "Fabushi Go Teams".to_string(),
            monthly_usd_micros: 20 * MICROS_PER_USD,
            monthly_cny_fen: 13_800,
            min_seats: 2,
            per_seat: true,
            extra_usage_default: true,
            features: vec![
                "2-seat minimum; every member gets +$5/mo higher cap per model than Go"
                    .to_string(),
                "Extra Usage overflow enabled by default".to_string(),
                "Workspace budgets, scoped service-account API keys, and shared BYOK providers"
                    .to_string(),
            ],
            included_models: go_models,
            processing_fee_bps: 0,
            processing_fee_fixed_micros: 0,
        },
        PlanCatalogEntry {
            plan_id: BillingPlanId::Credits,
            name: "Pay-As-You-Go Credits".to_string(),
            monthly_usd_micros: 0,
            monthly_cny_fen: 0,
            min_seats: 1,
            per_seat: false,
            extra_usage_default: true,
            features: vec![
                "Full frontier and open model catalog billed per 1M tokens".to_string(),
                "Transparent 4.6% + $0.31 pass-through card processing fee".to_string(),
                "Zero-negative-balance enforcement with optional auto-recharge".to_string(),
            ],
            included_models: all_models,
            processing_fee_bps: TOPUP_FEE_BPS,
            processing_fee_fixed_micros: TOPUP_FEE_FIXED_MICROS,
        },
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

fn free_model(model_id: &str, vendor: &str, display_name: &str) -> ModelPricingEntry {
    ModelPricingEntry {
        model_id: model_id.to_string(),
        vendor: vendor.to_string(),
        display_name: display_name.to_string(),
        is_free: true,
        included_in_go: false,
        go_monthly_cap_micros: None,
        go_plus_monthly_cap_micros: None,
        go_team_monthly_cap_micros: None,
        input_per_million_micros: 0,
        output_per_million_micros: 0,
        reasoning_per_million_micros: Some(0),
        cache_read_per_million_micros: 0,
        cache_write_5m_per_million_micros: 0,
        cache_write_1h_per_million_micros: 0,
        long_context: None,
    }
}

/// Returns the complete curated Fabushi model pricing catalog across Free, Go, and Frontier tiers.
#[allow(clippy::too_many_lines)]
pub fn model_catalog() -> Vec<ModelPricingEntry> {
    let m = MICROS_PER_USD;
    vec![
        // --- Curated Free Tier Models ---
        free_model("fabushi-free-coder", "fabushi", "Fabushi Free Coder"),
        free_model(
            "deepseek-v4.1-flash-free",
            "deepseek",
            "DeepSeek V4.1 Flash Free",
        ),
        free_model("mimo-v2.6-flash-free", "xiaomi", "MiMo V2.6 Flash Free"),
        free_model("big-pickle", "fabushi", "Big Pickle"),
        // --- Curated Go Subscription Pool Models (GoTeam = Go + $5/mo cap) ---
        ModelPricingEntry {
            model_id: "deepseek-v3.2".to_string(),
            vendor: "deepseek".to_string(),
            display_name: "DeepSeek V3.2".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 280_000,
            output_per_million_micros: 1_100_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 28_000,
            cache_write_5m_per_million_micros: 280_000,
            cache_write_1h_per_million_micros: 350_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "deepseek-r1".to_string(),
            vendor: "deepseek".to_string(),
            display_name: "DeepSeek R1".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 550_000,
            output_per_million_micros: 2_190_000,
            reasoning_per_million_micros: Some(2_190_000),
            cache_read_per_million_micros: 140_000,
            cache_write_5m_per_million_micros: 550_000,
            cache_write_1h_per_million_micros: 700_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "qwen3-coder-plus".to_string(),
            vendor: "qwen".to_string(),
            display_name: "Qwen3 Coder Plus".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 400_000,
            output_per_million_micros: 1_600_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 40_000,
            cache_write_5m_per_million_micros: 400_000,
            cache_write_1h_per_million_micros: 500_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "glm-4.5".to_string(),
            vendor: "zhipu".to_string(),
            display_name: "GLM-4.5".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 600_000,
            output_per_million_micros: 2_200_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 110_000,
            cache_write_5m_per_million_micros: 600_000,
            cache_write_1h_per_million_micros: 750_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "kimi-k2".to_string(),
            vendor: "moonshot".to_string(),
            display_name: "Kimi K2".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 600_000,
            output_per_million_micros: 2_500_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 150_000,
            cache_write_5m_per_million_micros: 600_000,
            cache_write_1h_per_million_micros: 750_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "minimax-m1".to_string(),
            vendor: "minimax".to_string(),
            display_name: "MiniMax M1".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 400_000,
            output_per_million_micros: 2_200_000,
            reasoning_per_million_micros: Some(2_200_000),
            cache_read_per_million_micros: 80_000,
            cache_write_5m_per_million_micros: 400_000,
            cache_write_1h_per_million_micros: 500_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "claude-haiku-4.5".to_string(),
            vendor: "anthropic".to_string(),
            display_name: "Claude Haiku 4.5".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(12 * m),
            go_plus_monthly_cap_micros: Some(48 * m),
            go_team_monthly_cap_micros: Some(17 * m),
            input_per_million_micros: m,
            output_per_million_micros: 5 * m,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 100_000,
            cache_write_5m_per_million_micros: 1_250_000,
            cache_write_1h_per_million_micros: 2 * m,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "gemini-2.5-flash".to_string(),
            vendor: "google".to_string(),
            display_name: "Gemini 2.5 Flash".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * m),
            go_plus_monthly_cap_micros: Some(60 * m),
            go_team_monthly_cap_micros: Some(20 * m),
            input_per_million_micros: 300_000,
            output_per_million_micros: 2_500_000,
            reasoning_per_million_micros: Some(3_500_000),
            cache_read_per_million_micros: 75_000,
            cache_write_5m_per_million_micros: 300_000,
            cache_write_1h_per_million_micros: 450_000,
            long_context: Some(LongContextTier {
                threshold_tokens: 200_000,
                input_per_million_micros: 600_000,
                output_per_million_micros: 5 * m,
                reasoning_per_million_micros: Some(7 * m),
                cache_read_per_million_micros: 150_000,
                cache_write_5m_per_million_micros: 600_000,
                cache_write_1h_per_million_micros: 900_000,
            }),
        },
        // Non-discounted Go caps ($10 / $40 / $15) for decision & embedding models
        ModelPricingEntry {
            model_id: "text-embedding-3-large".to_string(),
            vendor: "openai".to_string(),
            display_name: "Text Embedding 3 Large".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(10 * m),
            go_plus_monthly_cap_micros: Some(40 * m),
            go_team_monthly_cap_micros: Some(15 * m),
            input_per_million_micros: 130_000,
            output_per_million_micros: 0,
            reasoning_per_million_micros: Some(0),
            cache_read_per_million_micros: 0,
            cache_write_5m_per_million_micros: 0,
            cache_write_1h_per_million_micros: 0,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "system-one-decision".to_string(),
            vendor: "fabushi".to_string(),
            display_name: "System One Decision".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(10 * m),
            go_plus_monthly_cap_micros: Some(40 * m),
            go_team_monthly_cap_micros: Some(15 * m),
            input_per_million_micros: 500_000,
            output_per_million_micros: 1_500_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 125_000,
            cache_write_5m_per_million_micros: 500_000,
            cache_write_1h_per_million_micros: 625_000,
            long_context: None,
        },
        // --- Frontier Models (Pay-As-You-Go Credits & Workspace BYOK) ---
        ModelPricingEntry {
            model_id: "gpt-5".to_string(),
            vendor: "openai".to_string(),
            display_name: "GPT-5".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 1_250_000,
            output_per_million_micros: 10 * m,
            reasoning_per_million_micros: Some(10 * m),
            cache_read_per_million_micros: 125_000,
            cache_write_5m_per_million_micros: 1_250_000,
            cache_write_1h_per_million_micros: 1_500_000,
            long_context: Some(LongContextTier {
                threshold_tokens: 272_000,
                input_per_million_micros: 2_500_000,
                output_per_million_micros: 15 * m,
                reasoning_per_million_micros: Some(15 * m),
                cache_read_per_million_micros: 250_000,
                cache_write_5m_per_million_micros: 2_500_000,
                cache_write_1h_per_million_micros: 3 * m,
            }),
        },
        ModelPricingEntry {
            model_id: "gpt-4.1".to_string(),
            vendor: "openai".to_string(),
            display_name: "GPT-4.1".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 2 * m,
            output_per_million_micros: 8 * m,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 500_000,
            cache_write_5m_per_million_micros: 2 * m,
            cache_write_1h_per_million_micros: 2_500_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "o3".to_string(),
            vendor: "openai".to_string(),
            display_name: "OpenAI o3".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 2 * m,
            output_per_million_micros: 8 * m,
            reasoning_per_million_micros: Some(8 * m),
            cache_read_per_million_micros: 500_000,
            cache_write_5m_per_million_micros: 2 * m,
            cache_write_1h_per_million_micros: 2_500_000,
            long_context: None,
        },
        ModelPricingEntry {
            model_id: "claude-opus-4.5".to_string(),
            vendor: "anthropic".to_string(),
            display_name: "Claude Opus 4.5".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 15 * m,
            output_per_million_micros: 75 * m,
            reasoning_per_million_micros: Some(75 * m),
            cache_read_per_million_micros: 1_500_000,
            cache_write_5m_per_million_micros: 18_750_000,
            cache_write_1h_per_million_micros: 30 * m,
            long_context: Some(LongContextTier {
                threshold_tokens: 200_000,
                input_per_million_micros: 30 * m,
                output_per_million_micros: 112_500_000,
                reasoning_per_million_micros: Some(112_500_000),
                cache_read_per_million_micros: 3 * m,
                cache_write_5m_per_million_micros: 37_500_000,
                cache_write_1h_per_million_micros: 60 * m,
            }),
        },
        ModelPricingEntry {
            model_id: "claude-sonnet-4.5".to_string(),
            vendor: "anthropic".to_string(),
            display_name: "Claude Sonnet 4.5".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 3 * m,
            output_per_million_micros: 15 * m,
            reasoning_per_million_micros: Some(15 * m),
            cache_read_per_million_micros: 300_000,
            cache_write_5m_per_million_micros: 3_750_000,
            cache_write_1h_per_million_micros: 6 * m,
            long_context: Some(LongContextTier {
                threshold_tokens: 200_000,
                input_per_million_micros: 6 * m,
                output_per_million_micros: 22_500_000,
                reasoning_per_million_micros: Some(22_500_000),
                cache_read_per_million_micros: 600_000,
                cache_write_5m_per_million_micros: 7_500_000,
                cache_write_1h_per_million_micros: 12 * m,
            }),
        },
        ModelPricingEntry {
            model_id: "gemini-2.5-pro".to_string(),
            vendor: "google".to_string(),
            display_name: "Gemini 2.5 Pro".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 1_250_000,
            output_per_million_micros: 10 * m,
            reasoning_per_million_micros: Some(10 * m),
            cache_read_per_million_micros: 312_500,
            cache_write_5m_per_million_micros: 1_250_000,
            cache_write_1h_per_million_micros: 2 * m,
            long_context: Some(LongContextTier {
                threshold_tokens: 200_000,
                input_per_million_micros: 2_500_000,
                output_per_million_micros: 15 * m,
                reasoning_per_million_micros: Some(15 * m),
                cache_read_per_million_micros: 625_000,
                cache_write_5m_per_million_micros: 2_500_000,
                cache_write_1h_per_million_micros: 4 * m,
            }),
        },
        ModelPricingEntry {
            model_id: "grok-3".to_string(),
            vendor: "xai".to_string(),
            display_name: "Grok 3".to_string(),
            is_free: false,
            included_in_go: false,
            go_monthly_cap_micros: None,
            go_plus_monthly_cap_micros: None,
            go_team_monthly_cap_micros: None,
            input_per_million_micros: 3 * m,
            output_per_million_micros: 15 * m,
            reasoning_per_million_micros: Some(15 * m),
            cache_read_per_million_micros: 750_000,
            cache_write_5m_per_million_micros: 3 * m,
            cache_write_1h_per_million_micros: 4 * m,
            long_context: None,
        },
    ]
}

/// Normalizes a provider-prefixed model id (e.g. `openai/gpt-5` -> `gpt-5`) and looks it up.
pub fn lookup_model(model_id: &str) -> Option<ModelPricingEntry> {
    let trimmed = model_id.trim();
    let stripped = trimmed
        .split_once('/')
        .map_or(trimmed, |(_, suffix)| suffix.trim());
    model_catalog().into_iter().find(|entry| {
        entry.model_id.eq_ignore_ascii_case(trimmed)
            || entry.model_id.eq_ignore_ascii_case(stripped)
    })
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

fn select_rates(
    base: EffectiveRates,
    long_context: Option<&LongContextTier>,
    prompt_tokens: u64,
) -> EffectiveRates {
    if let Some(lc) = long_context
        && prompt_tokens > lc.threshold_tokens
    {
        return EffectiveRates {
            input: lc.input_per_million_micros,
            output: lc.output_per_million_micros,
            reasoning: lc
                .reasoning_per_million_micros
                .unwrap_or(lc.output_per_million_micros),
            cache_read: lc.cache_read_per_million_micros,
            cache_write_5m: lc.cache_write_5m_per_million_micros,
            cache_write_1h: lc.cache_write_1h_per_million_micros,
        };
    }
    base
}

fn cost_from_rates(tokens: &OpenCodeTokenBreakdown, rates: &EffectiveRates) -> i64 {
    let mut scaled: u128 = 0;
    scaled = scaled.saturating_add(u128::from(tokens.input) * u128::from(rates.input.max(0) as u64));
    scaled =
        scaled.saturating_add(u128::from(tokens.output) * u128::from(rates.output.max(0) as u64));
    scaled = scaled
        .saturating_add(u128::from(tokens.reasoning) * u128::from(rates.reasoning.max(0) as u64));
    scaled = scaled.saturating_add(
        u128::from(tokens.cache_read) * u128::from(rates.cache_read.max(0) as u64),
    );
    scaled = scaled.saturating_add(
        u128::from(tokens.cache_write_5m) * u128::from(rates.cache_write_5m.max(0) as u64),
    );
    scaled = scaled.saturating_add(
        u128::from(tokens.cache_write_1h) * u128::from(rates.cache_write_1h.max(0) as u64),
    );
    if scaled == 0 {
        return 0;
    }
    let micros = scaled.div_ceil(1_000_000);
    i64::try_from(micros).unwrap_or(i64::MAX)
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
        let base = EffectiveRates {
            input: ov.input_per_million_micros,
            output: ov.output_per_million_micros,
            reasoning: ov
                .reasoning_per_million_micros
                .unwrap_or(ov.output_per_million_micros),
            cache_read: ov.cache_read_per_million_micros,
            cache_write_5m: ov.cache_write_5m_per_million_micros,
            cache_write_1h: ov.cache_write_1h_per_million_micros,
        };
        let rates = select_rates(base, ov.long_context.as_ref(), prompt_tokens);
        return (cost_from_rates(tokens, &rates), false);
    }

    if let Some(entry) = lookup_model(model_id) {
        if entry.is_free {
            return (0, false);
        }
        let base = EffectiveRates {
            input: entry.input_per_million_micros,
            output: entry.output_per_million_micros,
            reasoning: entry
                .reasoning_per_million_micros
                .unwrap_or(entry.output_per_million_micros),
            cache_read: entry.cache_read_per_million_micros,
            cache_write_5m: entry.cache_write_5m_per_million_micros,
            cache_write_1h: entry.cache_write_1h_per_million_micros,
        };
        let rates = select_rates(base, entry.long_context.as_ref(), prompt_tokens);
        return (cost_from_rates(tokens, &rates), false);
    }

    // Fallback conservative estimate for unknown models
    let fallback = EffectiveRates {
        input: 3 * MICROS_PER_USD,
        output: 15 * MICROS_PER_USD,
        reasoning: 15 * MICROS_PER_USD,
        cache_read: 300_000,
        cache_write_5m: 3_750_000,
        cache_write_1h: 6 * MICROS_PER_USD,
    };
    (cost_from_rates(tokens, &fallback), true)
}
