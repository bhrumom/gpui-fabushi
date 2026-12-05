use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat};
use gpui_telegram_proto::{GoAllowanceWindow, GoAllowanceWindows};

use crate::budgets::month_window_bounds_utc;

/// Parts-per-million denominator representing 100% of a monthly Go allowance.
pub const PPM_SCALE: i64 = 1_000_000;
/// 5-hour rolling window cap: 20% of monthly allowance.
pub const ROLLING_WINDOW_CAP_PPM: i64 = 200_000;
/// Weekly window cap (resets Monday 00:00 UTC): 50% of monthly allowance.
pub const WEEKLY_WINDOW_CAP_PPM: i64 = 500_000;
/// Monthly billing period window cap: 100% of monthly allowance.
pub const MONTHLY_WINDOW_CAP_PPM: i64 = 1_000_000;
/// 5-hour rolling window duration in milliseconds.
pub const ROLLING_WINDOW_DURATION_MS: i64 = 5 * 3_600 * 1_000;
/// Milliseconds in one UTC calendar day.
pub const DAY_MS: i64 = 86_400 * 1_000;

/// Formats epoch milliseconds as an RFC 3339 UTC timestamp (`...Z`).
pub fn format_rfc3339_utc(epoch_ms: i64) -> String {
    DateTime::from_timestamp_millis(epoch_ms)
        .unwrap_or(DateTime::UNIX_EPOCH)
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Returns the `(start_ms, end_ms)` bounds of a 5-hour rolling window starting on first use.
pub fn rolling_window_bounds(first_use_or_now_ms: i64) -> (i64, i64) {
    (
        first_use_or_now_ms,
        first_use_or_now_ms.saturating_add(ROLLING_WINDOW_DURATION_MS),
    )
}

/// Returns the `(start_ms, end_ms)` bounds of the UTC ISO week (`[Monday 00:00 UTC, next Monday 00:00 UTC)`).
pub fn weekly_window_bounds_utc(now_ms: i64) -> (i64, i64) {
    let dt = DateTime::from_timestamp_millis(now_ms).unwrap_or(DateTime::UNIX_EPOCH);
    let days_since_monday = i64::from(dt.weekday().num_days_from_monday());
    let day_start = NaiveDate::from_ymd_opt(dt.year(), dt.month(), dt.day())
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| ndt.and_utc().timestamp_millis())
        .unwrap_or(0);
    let week_start = day_start.saturating_sub(days_since_monday.saturating_mul(DAY_MS));
    let week_end = week_start.saturating_add(7 * DAY_MS);
    (week_start, week_end)
}

/// Returns the active monthly billing period `(start_ms, end_ms)` covering `now_ms`.
///
/// If valid positive subscription period bounds are supplied (`period_start_ms > 0` and
/// `period_end_ms > period_start_ms`), aligns to those period boundaries (advancing by period
/// length if `now_ms >= period_end_ms`). Otherwise falls back to calendar UTC month bounds.
pub fn monthly_window_bounds(period_start_ms: i64, period_end_ms: i64, now_ms: i64) -> (i64, i64) {
    if period_start_ms > 0 && period_end_ms > period_start_ms {
        if now_ms < period_end_ms {
            return (period_start_ms, period_end_ms);
        }
        let period_len = period_end_ms - period_start_ms;
        let elapsed = now_ms - period_start_ms;
        let periods = elapsed / period_len;
        let start = period_start_ms.saturating_add(periods.saturating_mul(period_len));
        let end = start.saturating_add(period_len);
        return (start, end);
    }
    month_window_bounds_utc(now_ms)
}

/// Computes normalized Go allowance consumption in parts-per-million (`1_000_000 = 100%`).
///
/// Uses ceiling division in `i128` so exact fractions (e.g. `$1.50 / $15 = 100_000` PPM,
/// `$6.00 / $60 = 100_000` PPM) are exact while tiny positive costs never silently round down to 0.
pub fn compute_allowance_ppm(list_cost_micros: i64, model_monthly_cap_micros: i64) -> i64 {
    if list_cost_micros <= 0 {
        return 0;
    }
    if model_monthly_cap_micros <= 0 {
        return PPM_SCALE;
    }
    let num = i128::from(list_cost_micros) * i128::from(PPM_SCALE);
    let den = i128::from(model_monthly_cap_micros);
    let ppm = (num + den - 1) / den;
    i64::try_from(ppm).unwrap_or(i64::MAX)
}

/// Result of evaluating a request against all three concurrent Go allowance windows.
#[derive(Debug, Clone, PartialEq)]
pub struct GoWindowEvaluation {
    pub windows: GoAllowanceWindows,
    pub allowed: bool,
    pub limit_name: Option<String>,
    pub resets_at_ms: Option<i64>,
    pub retry_after_secs: Option<u64>,
}

fn build_window_state(
    used_ppm: i64,
    cap_ppm: i64,
    resets_at_ms: i64,
    requested_ppm: i64,
) -> (GoAllowanceWindow, bool) {
    let clamped_used = used_ppm.max(0);
    let safe_req = requested_ppm.max(0);
    let exceeded = clamped_used >= cap_ppm
        || (safe_req > 0 && clamped_used.saturating_add(safe_req) > cap_ppm);
    let percent = if cap_ppm <= 0 {
        100.0
    } else {
        ((clamped_used as f64 / cap_ppm as f64) * 100.0).clamp(0.0, 100.0)
    };
    let status = if exceeded { "rate-limited" } else { "ok" }.to_string();
    let window = GoAllowanceWindow {
        status,
        percent,
        used_ppm: clamped_used,
        limit_ppm: cap_ppm,
        resets_at: format_rfc3339_utc(resets_at_ms),
        resets_at_ms,
    };
    (window, exceeded)
}

/// Evaluates rolling (20%), weekly (50%), and monthly (100%) Go allowance windows concurrently.
///
/// When multiple windows are exceeded simultaneously, reports the longest-horizon blocking
/// window (`monthly` > `weekly` > `rolling`) so `Retry-After` accurately reflects when quota
/// becomes usable again.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_go_windows(
    rolling_used_ppm: i64,
    rolling_resets_at_ms: i64,
    weekly_used_ppm: i64,
    weekly_resets_at_ms: i64,
    monthly_used_ppm: i64,
    monthly_resets_at_ms: i64,
    requested_ppm: i64,
    now_ms: i64,
) -> GoWindowEvaluation {
    let (rolling, rolling_exceeded) = build_window_state(
        rolling_used_ppm,
        ROLLING_WINDOW_CAP_PPM,
        rolling_resets_at_ms,
        requested_ppm,
    );
    let (weekly, weekly_exceeded) = build_window_state(
        weekly_used_ppm,
        WEEKLY_WINDOW_CAP_PPM,
        weekly_resets_at_ms,
        requested_ppm,
    );
    let (monthly, monthly_exceeded) = build_window_state(
        monthly_used_ppm,
        MONTHLY_WINDOW_CAP_PPM,
        monthly_resets_at_ms,
        requested_ppm,
    );

    let blocking = if monthly_exceeded {
        Some(("monthly", monthly_resets_at_ms))
    } else if weekly_exceeded {
        Some(("weekly", weekly_resets_at_ms))
    } else if rolling_exceeded {
        Some(("rolling", rolling_resets_at_ms))
    } else {
        None
    };

    let (allowed, limit_name, resets_at_ms, retry_after_secs) = match blocking {
        None => (true, None, None, None),
        Some((name, reset_ms)) => {
            let delta_ms = reset_ms.saturating_sub(now_ms).max(0);
            let secs = if delta_ms == 0 {
                0
            } else {
                u64::try_from((delta_ms + 999) / 1_000).unwrap_or(u64::MAX)
            };
            (false, Some(name.to_string()), Some(reset_ms), Some(secs))
        }
    };

    GoWindowEvaluation {
        windows: GoAllowanceWindows {
            rolling,
            weekly,
            monthly,
        },
        allowed,
        limit_name,
        resets_at_ms,
        retry_after_secs,
    }
}

/// Clamps a prepaid credit debit so workspace balance NEVER drops below zero.
///
/// Returns `(actual_charged_micros, new_balance_micros)` with `new_balance_micros >= 0`.
pub fn clamp_non_negative_debit(balance_micros: i64, charge_micros: i64) -> (i64, i64) {
    let safe_balance = balance_micros.max(0);
    let safe_charge = charge_micros.max(0);
    let actual_charged = safe_balance.min(safe_charge);
    let new_balance = safe_balance - actual_charged;
    (actual_charged, new_balance)
}

/// Returns the grace-period renewal retry delay for credit-funded Go subscriptions:
/// attempt `0 -> +1d`, `1 -> +3d`, `2 -> +7d`, `>= 3 -> None` (end subscription).
pub fn grace_retry_delay_ms(attempt: u32) -> Option<i64> {
    match attempt {
        0 => Some(DAY_MS),
        1 => Some(3 * DAY_MS),
        2 => Some(7 * DAY_MS),
        _ => None,
    }
}
