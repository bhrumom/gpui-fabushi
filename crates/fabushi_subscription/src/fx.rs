//! Exact integer FX conversion (`CNY <-> USD`), 30/90/365-day Go time-pass pricing,
//! unified multi-rail [`CheckoutQuote`] calculation, mid-stream disconnect token estimation,
//! and upstream cost / gross margin accounting.

use gpui_telegram_proto::{BillingPaymentRail, BillingPlanId, OpenCodeTokenBreakdown};
use serde::{Deserialize, Serialize};

use crate::catalog::{
    MICROS_PER_USD, calculate_topup_fee_micros, plan_entry, subscription_price_usd_micros,
};
use crate::error::SubscriptionError;

/// Default locked FX rate expressed in CNY fen per `$1.00 USD` (`720` = `¥7.20 / $1.00`).
pub const DEFAULT_CNY_PER_USD_FEN: i64 = 720;
/// Lower safety clamp for `FABUSHI_CNY_PER_USD_FEN` (`¥1.00 / $1.00`).
pub const MIN_CNY_PER_USD_FEN: i64 = 100;
/// Upper safety clamp for `FABUSHI_CNY_PER_USD_FEN` (`¥50.00 / $1.00`).
pub const MAX_CNY_PER_USD_FEN: i64 = 5_000;
/// Micro-units of CNY per 1 fen (`¥0.01 = 10_000` micros, matching `¥1.00 = 1_000_000` micros).
pub const MICROS_PER_CNY_FEN: i64 = 10_000;
/// Basis-point denominator (`10_000 bps = 100%`).
pub const BPS_SCALE: i64 = 10_000;

/// Standard 30-day monthly pass duration.
pub const TIME_PASS_DAYS_30: u32 = 30;
/// Standard 90-day quarterly pass duration (5% discount).
pub const TIME_PASS_DAYS_90: u32 = 90;
/// Standard 365-day annual pass duration (15% discount).
pub const TIME_PASS_DAYS_365: u32 = 365;
/// Discount in basis points for 90-day passes (`5% = 500 bps`).
pub const TIME_PASS_DISCOUNT_90D_BPS: u32 = 500;
/// Discount in basis points for 365-day passes (`15% = 1500 bps`).
pub const TIME_PASS_DISCOUNT_365D_BPS: u32 = 1_500;

/// Environment variable overriding the default CNY-per-USD rate in fen.
pub const ENV_CNY_PER_USD_FEN: &str = "FABUSHI_CNY_PER_USD_FEN";

/// Clamps a CNY-per-USD fen rate to the safe operational bounds (`100..=5000`).
pub const fn clamp_cny_per_usd_fen(rate_fen: i64) -> i64 {
    if rate_fen < MIN_CNY_PER_USD_FEN {
        MIN_CNY_PER_USD_FEN
    } else if rate_fen > MAX_CNY_PER_USD_FEN {
        MAX_CNY_PER_USD_FEN
    } else {
        rate_fen
    }
}

/// Parses an optional CNY-per-USD rate string and clamps it into `100..=5000`,
/// falling back to [`DEFAULT_CNY_PER_USD_FEN`] when absent or invalid.
pub fn cny_per_usd_fen_from_str(raw: Option<&str>) -> i64 {
    match raw.and_then(|s| s.trim().parse::<i64>().ok()) {
        Some(v) => clamp_cny_per_usd_fen(v),
        None => DEFAULT_CNY_PER_USD_FEN,
    }
}

/// Reads `FABUSHI_CNY_PER_USD_FEN` from the process environment (clamped to `100..=5000`).
pub fn cny_per_usd_fen_from_env() -> i64 {
    let raw = std::env::var(ENV_CNY_PER_USD_FEN).ok();
    cny_per_usd_fen_from_str(raw.as_deref())
}

fn validate_fx_rate(cny_per_usd_fen: i64) -> Result<i64, SubscriptionError> {
    if !(MIN_CNY_PER_USD_FEN..=MAX_CNY_PER_USD_FEN).contains(&cny_per_usd_fen) {
        return Err(SubscriptionError::InvalidInput(format!(
            "cny_per_usd_fen must be in {MIN_CNY_PER_USD_FEN}..={MAX_CNY_PER_USD_FEN}, got {cny_per_usd_fen}"
        )));
    }
    Ok(cny_per_usd_fen)
}

/// Converts USD micro-dollars to exact CNY fen using half-up integer rounding.
///
/// Example: `$10.00` (`10_000_000` micros) at `720` fen/USD -> `7_200` fen (`¥72.00`).
pub fn usd_micros_to_cny_fen(
    usd_micros: i64,
    cny_per_usd_fen: i64,
) -> Result<i64, SubscriptionError> {
    if usd_micros < 0 {
        return Err(SubscriptionError::InvalidInput(
            "usd_micros must be non-negative".to_string(),
        ));
    }
    let rate = validate_fx_rate(cny_per_usd_fen)?;
    if usd_micros == 0 {
        return Ok(0);
    }
    let num = i128::from(usd_micros) * i128::from(rate) + i128::from(MICROS_PER_USD / 2);
    let fen = num / i128::from(MICROS_PER_USD);
    i64::try_from(fen)
        .map_err(|_| SubscriptionError::MathOverflow("usd_micros_to_cny_fen overflow".to_string()))
}

/// Converts CNY fen to exact USD micro-dollars using half-up integer rounding.
///
/// Example: `7_200` fen (`¥72.00`) at `720` fen/USD -> `10_000_000` micros (`$10.00`).
pub fn cny_fen_to_usd_micros(
    cny_fen: i64,
    cny_per_usd_fen: i64,
) -> Result<i64, SubscriptionError> {
    if cny_fen < 0 {
        return Err(SubscriptionError::InvalidInput(
            "cny_fen must be non-negative".to_string(),
        ));
    }
    let rate = validate_fx_rate(cny_per_usd_fen)?;
    if cny_fen == 0 {
        return Ok(0);
    }
    let rate_128 = i128::from(rate);
    let num = i128::from(cny_fen) * i128::from(MICROS_PER_USD) + (rate_128 / 2);
    let micros = num / rate_128;
    i64::try_from(micros)
        .map_err(|_| SubscriptionError::MathOverflow("cny_fen_to_usd_micros overflow".to_string()))
}

/// Converts CNY fen to invoice micro-units (`1 fen = 10_000` CNY micros).
pub fn cny_fen_to_micros(cny_fen: i64) -> Result<i64, SubscriptionError> {
    if cny_fen < 0 {
        return Err(SubscriptionError::InvalidInput(
            "cny_fen must be non-negative".to_string(),
        ));
    }
    cny_fen
        .checked_mul(MICROS_PER_CNY_FEN)
        .ok_or_else(|| SubscriptionError::MathOverflow("cny_fen_to_micros overflow".to_string()))
}

/// Converts CNY invoice micro-units to fen using half-up integer rounding.
pub fn cny_micros_to_fen(cny_micros: i64) -> Result<i64, SubscriptionError> {
    if cny_micros < 0 {
        return Err(SubscriptionError::InvalidInput(
            "cny_micros must be non-negative".to_string(),
        ));
    }
    let fen = (i128::from(cny_micros) + i128::from(MICROS_PER_CNY_FEN / 2))
        / i128::from(MICROS_PER_CNY_FEN);
    i64::try_from(fen)
        .map_err(|_| SubscriptionError::MathOverflow("cny_micros_to_fen overflow".to_string()))
}

/// Pricing breakdown for non-auto-renewing or prepaid Go / Go Plus / Go Team duration passes
/// (`30d` = 0% off, `90d` = 5% off, `365d` = 15% off) in both USD micros and CNY fen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimePassPricing {
    pub plan_id: BillingPlanId,
    pub seat_count: u32,
    pub duration_days: u32,
    pub months_equivalent: u32,
    pub discount_bps: u32,
    pub usd_micros: i64,
    pub cny_fen: i64,
    pub cny_micros: i64,
}

impl TimePassPricing {
    /// Returns all supported time-pass durations in days (`[30, 90, 365]`).
    pub const fn supported_durations() -> &'static [u32] {
        &[TIME_PASS_DAYS_30, TIME_PASS_DAYS_90, TIME_PASS_DAYS_365]
    }

    /// Computes exact USD micros and CNY fen pricing for a Go-family plan and duration.
    pub fn calculate(
        plan_id: BillingPlanId,
        seat_count: u32,
        duration_days: u32,
    ) -> Result<Self, SubscriptionError> {
        if !plan_id.is_go_plan() {
            return Err(SubscriptionError::InvalidInput(format!(
                "time-pass pricing is only supported for go/go_plus/go_team plans, got `{plan_id}`"
            )));
        }
        let (months_equivalent, discount_bps) = match duration_days {
            TIME_PASS_DAYS_30 => (1u32, 0u32),
            TIME_PASS_DAYS_90 => (3u32, TIME_PASS_DISCOUNT_90D_BPS),
            TIME_PASS_DAYS_365 => (12u32, TIME_PASS_DISCOUNT_365D_BPS),
            other => {
                return Err(SubscriptionError::InvalidInput(format!(
                    "unsupported duration_days `{other}`; supported values are 30, 90, 365"
                )));
            }
        };

        let monthly_usd = subscription_price_usd_micros(plan_id, seat_count)?;
        let entry = plan_entry(plan_id);
        let effective_seats = if entry.per_seat {
            i64::from(seat_count)
        } else {
            1
        };
        let monthly_cny_fen = entry
            .monthly_cny_fen
            .checked_mul(effective_seats)
            .ok_or_else(|| {
                SubscriptionError::MathOverflow("monthly CNY pass price overflow".to_string())
            })?;

        let keep_bps = i128::from(BPS_SCALE) - i128::from(discount_bps);
        let usd_128 = (i128::from(monthly_usd) * i128::from(months_equivalent) * keep_bps
            + i128::from(BPS_SCALE / 2))
            / i128::from(BPS_SCALE);
        let cny_fen_128 = (i128::from(monthly_cny_fen) * i128::from(months_equivalent) * keep_bps
            + i128::from(BPS_SCALE / 2))
            / i128::from(BPS_SCALE);

        let usd_micros = i64::try_from(usd_128)
            .map_err(|_| SubscriptionError::MathOverflow("pass USD price overflow".to_string()))?;
        let cny_fen = i64::try_from(cny_fen_128)
            .map_err(|_| SubscriptionError::MathOverflow("pass CNY fen overflow".to_string()))?;
        let cny_micros = cny_fen_to_micros(cny_fen)?;

        Ok(Self {
            plan_id,
            seat_count: if entry.per_seat { seat_count } else { 1 },
            duration_days,
            months_equivalent,
            discount_bps,
            usd_micros,
            cny_fen,
            cny_micros,
        })
    }

    /// Returns all supported duration pass quotes (`30d`, `90d`, `365d`) for a Go-family plan.
    pub fn all_for_plan(
        plan_id: BillingPlanId,
        seat_count: u32,
    ) -> Result<Vec<Self>, SubscriptionError> {
        Self::supported_durations()
            .iter()
            .map(|&days| Self::calculate(plan_id, seat_count, days))
            .collect()
    }
}

/// Authoritative checkout quote shared across Stripe, Alipay, WeChat Pay, and Credit balance.
///
/// Guarantees that:
/// - Stripe credit top-ups apply the transparent `4.6% + $0.31` pass-through fee (`0` fee on subs).
/// - Alipay/WeChat CNY checkouts lock an exact CNY fen charge alongside `credited_usd_micros`.
/// - Credit-balance subscription purchases carry `0` processing fee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutQuote {
    pub rail: BillingPaymentRail,
    pub currency: String,
    pub subtotal_micros: i64,
    pub fee_micros: i64,
    pub total_micros: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credited_usd_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cny_fen: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cny_per_usd_fen: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_days: Option<u32>,
}

fn resolve_rail_currency(
    rail: BillingPaymentRail,
    currency_override: Option<&str>,
) -> Result<String, SubscriptionError> {
    let default_currency = match rail {
        BillingPaymentRail::Stripe | BillingPaymentRail::Credit => "USD",
        BillingPaymentRail::Alipay | BillingPaymentRail::Wechat => "CNY",
        other => {
            return Err(SubscriptionError::InvalidInput(format!(
                "payment rail `{other}` is not supported for checkout"
            )));
        }
    };
    let currency = currency_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_currency)
        .to_ascii_uppercase();

    let allowed = match rail {
        BillingPaymentRail::Stripe | BillingPaymentRail::Credit => currency == "USD",
        BillingPaymentRail::Alipay | BillingPaymentRail::Wechat => {
            currency == "CNY" || currency == "USD"
        }
        _ => false,
    };
    if !allowed {
        return Err(SubscriptionError::InvalidInput(format!(
            "currency `{currency}` is not supported for payment rail `{rail}`"
        )));
    }
    Ok(currency)
}

impl CheckoutQuote {
    /// Calculates an authoritative checkout quote for a Go-family subscription or 30/90/365d time-pass.
    pub fn for_subscription(
        plan_id: BillingPlanId,
        seat_count: u32,
        duration_days: Option<u32>,
        rail: BillingPaymentRail,
        currency_override: Option<&str>,
        cny_per_usd_fen: i64,
    ) -> Result<Self, SubscriptionError> {
        let days = duration_days.unwrap_or(TIME_PASS_DAYS_30);
        let pass = TimePassPricing::calculate(plan_id, seat_count, days)?;

        if !matches!(
            rail,
            BillingPaymentRail::Stripe
                | BillingPaymentRail::Credit
                | BillingPaymentRail::Alipay
                | BillingPaymentRail::Wechat
        ) {
            return Err(SubscriptionError::InvalidInput(format!(
                "payment rail `{rail}` is not supported for subscription checkout"
            )));
        }
        let currency = resolve_rail_currency(rail, currency_override)?;

        if currency == "CNY" {
            let locked_rate = validate_fx_rate(cny_per_usd_fen)?;
            Ok(Self {
                rail,
                currency,
                subtotal_micros: pass.cny_micros,
                fee_micros: 0,
                total_micros: pass.cny_micros,
                credited_usd_micros: None,
                cny_fen: Some(pass.cny_fen),
                cny_per_usd_fen: Some(locked_rate),
                duration_days: Some(days),
            })
        } else {
            Ok(Self {
                rail,
                currency,
                subtotal_micros: pass.usd_micros,
                fee_micros: 0,
                total_micros: pass.usd_micros,
                credited_usd_micros: None,
                cny_fen: None,
                cny_per_usd_fen: None,
                duration_days: Some(days),
            })
        }
    }

    /// Calculates an authoritative checkout quote for a prepaid workspace credit top-up.
    pub fn for_credits(
        amount_usd_micros: i64,
        rail: BillingPaymentRail,
        currency_override: Option<&str>,
        cny_per_usd_fen: i64,
    ) -> Result<Self, SubscriptionError> {
        if amount_usd_micros < MICROS_PER_USD {
            return Err(SubscriptionError::InvalidInput(
                "credit top-up requires at least $1.00 (1_000_000 micros)".to_string(),
            ));
        }

        match rail {
            BillingPaymentRail::Stripe => {
                let currency = resolve_rail_currency(rail, currency_override)?;
                let fee_micros = calculate_topup_fee_micros(amount_usd_micros)?;
                let total_micros = amount_usd_micros.checked_add(fee_micros).ok_or_else(|| {
                    SubscriptionError::MathOverflow("stripe credit total overflow".to_string())
                })?;
                Ok(Self {
                    rail,
                    currency,
                    subtotal_micros: amount_usd_micros,
                    fee_micros,
                    total_micros,
                    credited_usd_micros: Some(amount_usd_micros),
                    cny_fen: None,
                    cny_per_usd_fen: None,
                    duration_days: None,
                })
            }
            BillingPaymentRail::Alipay | BillingPaymentRail::Wechat => {
                let currency = resolve_rail_currency(rail, currency_override)?;
                if currency == "CNY" {
                    let rate = validate_fx_rate(cny_per_usd_fen)?;
                    let fen = usd_micros_to_cny_fen(amount_usd_micros, rate)?;
                    let cny_micros = cny_fen_to_micros(fen)?;
                    Ok(Self {
                        rail,
                        currency,
                        subtotal_micros: cny_micros,
                        fee_micros: 0,
                        total_micros: cny_micros,
                        credited_usd_micros: Some(amount_usd_micros),
                        cny_fen: Some(fen),
                        cny_per_usd_fen: Some(rate),
                        duration_days: None,
                    })
                } else {
                    Ok(Self {
                        rail,
                        currency,
                        subtotal_micros: amount_usd_micros,
                        fee_micros: 0,
                        total_micros: amount_usd_micros,
                        credited_usd_micros: Some(amount_usd_micros),
                        cny_fen: None,
                        cny_per_usd_fen: None,
                        duration_days: None,
                    })
                }
            }
            other => Err(SubscriptionError::InvalidInput(format!(
                "payment rail `{other}` is not supported for credit top-up checkout"
            ))),
        }
    }
}

/// Estimates token usage for an aborted/disconnected streaming inference turn so partial
/// output settles fairly instead of releasing 100% of the reservation free.
///
/// Uses conservative 4 UTF-8 bytes per token (`ceil(bytes / 4)`) with a minimum of `1` token
/// whenever a non-zero number of bytes was emitted.
pub fn estimate_partial_stream_tokens(
    estimated_prompt_tokens: u64,
    emitted_output_bytes: usize,
    emitted_reasoning_bytes: usize,
) -> OpenCodeTokenBreakdown {
    let bytes_to_tokens = |bytes: usize| -> u64 {
        if bytes == 0 {
            0
        } else {
            (bytes as u64).div_ceil(4).max(1)
        }
    };
    OpenCodeTokenBreakdown {
        input: estimated_prompt_tokens,
        output: bytes_to_tokens(emitted_output_bytes),
        reasoning: bytes_to_tokens(emitted_reasoning_bytes),
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
    }
}

/// Computes estimated upstream provider COGS in USD micro-dollars from the catalog list/billed
/// cost and the upstream route's `cost_multiplier_bps` (`10_000 = 1.0x`).
pub fn compute_upstream_cost_micros(billed_cost_micros: i64, cost_multiplier_bps: u32) -> i64 {
    if billed_cost_micros <= 0 || cost_multiplier_bps == 0 {
        return 0;
    }
    let scaled = (i128::from(billed_cost_micros) * i128::from(cost_multiplier_bps)
        + i128::from(BPS_SCALE / 2))
        / i128::from(BPS_SCALE);
    i64::try_from(scaled).unwrap_or(i64::MAX)
}

/// Computes gross margin in USD micro-dollars (`revenue - upstream_cost`).
pub fn compute_gross_margin_micros(revenue_micros: i64, upstream_cost_micros: i64) -> i64 {
    revenue_micros.saturating_sub(upstream_cost_micros)
}

/// Computes gross margin percentage in basis points (`10_000 = 100.00%`; returns `0` if revenue <= 0).
pub fn compute_gross_margin_bps(revenue_micros: i64, upstream_cost_micros: i64) -> i64 {
    if revenue_micros <= 0 {
        return 0;
    }
    let margin = i128::from(revenue_micros) - i128::from(upstream_cost_micros);
    let bps = (margin * i128::from(BPS_SCALE)) / i128::from(revenue_micros);
    i64::try_from(bps).unwrap_or(0)
}
