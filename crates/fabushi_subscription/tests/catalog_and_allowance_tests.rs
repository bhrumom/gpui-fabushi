use chrono::{TimeZone, Utc};
use fabushi_subscription::allowance::{
    DAY_MS, MONTHLY_WINDOW_CAP_PPM, PPM_SCALE, ROLLING_WINDOW_CAP_PPM, ROLLING_WINDOW_DURATION_MS,
    WEEKLY_WINDOW_CAP_PPM, clamp_non_negative_debit, compute_allowance_ppm, evaluate_go_windows,
    grace_retry_delay_ms, monthly_window_bounds, rolling_window_bounds, weekly_window_bounds_utc,
};
use fabushi_subscription::catalog::{
    LongContextTier, MICROS_PER_USD, ModelCostOverride, calculate_token_cost_micros,
    calculate_topup_fee_micros, lookup_model, model_catalog, model_go_monthly_cap_micros,
    plan_catalog, plan_entry, subscription_price_usd_micros,
};
use gpui_telegram_proto::{BillingPlanId, OpenCodeTokenBreakdown};

#[test]
fn plan_catalog_prices_seats_and_processing_fees() {
    let catalog = plan_catalog();
    assert_eq!(catalog.len(), 5);

    let free = plan_entry(BillingPlanId::Free);
    assert_eq!(free.monthly_usd_micros, 0);
    assert_eq!(free.monthly_cny_fen, 0);
    assert!(!free.included_models.is_empty());

    let go = plan_entry(BillingPlanId::Go);
    assert_eq!(go.monthly_usd_micros, 10 * MICROS_PER_USD);
    assert_eq!(go.monthly_cny_fen, 6_800);
    assert!(!go.extra_usage_default);

    let go_plus = plan_entry(BillingPlanId::GoPlus);
    assert_eq!(go_plus.monthly_usd_micros, 40 * MICROS_PER_USD);
    assert_eq!(go_plus.monthly_cny_fen, 26_800);

    let go_team = plan_entry(BillingPlanId::GoTeam);
    assert_eq!(go_team.monthly_usd_micros, 20 * MICROS_PER_USD);
    assert_eq!(go_team.min_seats, 2);
    assert!(go_team.per_seat);
    assert!(go_team.extra_usage_default);

    let credits = plan_entry(BillingPlanId::Credits);
    assert_eq!(credits.processing_fee_bps, 460);
    assert_eq!(credits.processing_fee_fixed_micros, 310_000);

    assert!(subscription_price_usd_micros(BillingPlanId::GoTeam, 1).is_err());
    assert_eq!(
        subscription_price_usd_micros(BillingPlanId::GoTeam, 2).unwrap(),
        40 * MICROS_PER_USD
    );
    assert_eq!(
        subscription_price_usd_micros(BillingPlanId::GoTeam, 5).unwrap(),
        100 * MICROS_PER_USD
    );
}

#[test]
fn topup_processing_fee_matches_transparent_formula() {
    // $50.00 -> 4.6% ($2.30) + $0.31 = $2.61 fee, $52.61 total
    let fee_50 = calculate_topup_fee_micros(50 * MICROS_PER_USD).unwrap();
    assert_eq!(fee_50, 2_610_000);
    assert_eq!(50 * MICROS_PER_USD + fee_50, 52_610_000);

    // $10.00 -> $0.46 + $0.31 = $0.77
    assert_eq!(calculate_topup_fee_micros(10 * MICROS_PER_USD).unwrap(), 770_000);
    // $100.00 -> $4.60 + $0.31 = $4.91
    assert_eq!(
        calculate_topup_fee_micros(100 * MICROS_PER_USD).unwrap(),
        4_910_000
    );

    assert!(calculate_topup_fee_micros(0).is_err());
    assert!(calculate_topup_fee_micros(-100).is_err());
}

#[test]
fn model_catalog_go_caps_and_six_bucket_token_pricing() {
    let models = model_catalog();
    assert!(models.iter().any(|m| m.is_free && m.model_id == "fabushi-free-coder"));
    assert!(models.iter().any(|m| m.is_free && m.model_id == "big-pickle"));

    // Verify GoTeam cap == Go cap + $5/mo on all Go models
    for m in models.iter().filter(|m| m.included_in_go) {
        let go_cap = m.go_monthly_cap_micros.expect("go cap");
        let team_cap = m.go_team_monthly_cap_micros.expect("go team cap");
        assert_eq!(team_cap, go_cap + 5 * MICROS_PER_USD, "model {}", m.model_id);
    }

    // Non-discounted embedding / decision caps: $10 / $40 / $15
    assert_eq!(
        model_go_monthly_cap_micros("text-embedding-3-large", BillingPlanId::Go),
        Some(10 * MICROS_PER_USD)
    );
    assert_eq!(
        model_go_monthly_cap_micros("text-embedding-3-large", BillingPlanId::GoPlus),
        Some(40 * MICROS_PER_USD)
    );
    assert_eq!(
        model_go_monthly_cap_micros("text-embedding-3-large", BillingPlanId::GoTeam),
        Some(15 * MICROS_PER_USD)
    );

    // Provider-prefixed lookup
    assert_eq!(lookup_model("openai/gpt-5").unwrap().model_id, "gpt-5");

    // Free model costs 0 and is not estimated
    let tokens = OpenCodeTokenBreakdown {
        input: 500_000,
        output: 200_000,
        reasoning: 100_000,
        cache_read: 100_000,
        cache_write_5m: 50_000,
        cache_write_1h: 50_000,
    };
    assert_eq!(calculate_token_cost_micros("big-pickle", &tokens, None), (0, false));

    // Frontier standard vs long-context (>200K) for claude-sonnet-4.5
    let normal_tokens = OpenCodeTokenBreakdown {
        input: 100_000,       // $0.30
        output: 10_000,       // $0.15
        reasoning: 10_000,    // $0.15
        cache_read: 50_000,   // $0.015
        cache_write_5m: 20_000, // $0.075
        cache_write_1h: 10_000, // $0.06
    };
    // Prompt = 100K + 50K + 20K + 10K = 180K <= 200K -> standard tier
    let (std_cost, est) = calculate_token_cost_micros("claude-sonnet-4.5", &normal_tokens, None);
    assert!(!est);
    assert_eq!(std_cost, 300_000 + 150_000 + 150_000 + 15_000 + 75_000 + 60_000);

    // Prompt = 250K > 200K -> long context tier ($6/M input, $22.5/M output)
    let long_tokens = OpenCodeTokenBreakdown {
        input: 250_000,
        output: 100_000,
        ..Default::default()
    };
    let (lc_cost, est2) = calculate_token_cost_micros("claude-sonnet-4.5", &long_tokens, None);
    assert!(!est2);
    assert_eq!(lc_cost, 1_500_000 + 2_250_000);

    // GPT-5 long context threshold 272K
    let gpt5_below = OpenCodeTokenBreakdown { input: 272_000, ..Default::default() };
    let gpt5_above = OpenCodeTokenBreakdown { input: 272_001, ..Default::default() };
    let (c_below, _) = calculate_token_cost_micros("gpt-5", &gpt5_below, None);
    let (c_above, _) = calculate_token_cost_micros("gpt-5", &gpt5_above, None);
    assert_eq!(c_below, 340_000); // 0.272 * $1.25
    assert!(c_above > 680_000);   // > 0.272 * $2.50

    // Custom BYOK override
    let ov = ModelCostOverride {
        input_per_million_micros: 1_000_000,
        output_per_million_micros: 2_000_000,
        reasoning_per_million_micros: None,
        cache_read_per_million_micros: 100_000,
        cache_write_5m_per_million_micros: 1_000_000,
        cache_write_1h_per_million_micros: 1_500_000,
        long_context: Some(LongContextTier {
            threshold_tokens: 100_000,
            input_per_million_micros: 2_000_000,
            output_per_million_micros: 4_000_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 200_000,
            cache_write_5m_per_million_micros: 2_000_000,
            cache_write_1h_per_million_micros: 3_000_000,
        }),
    };
    let (ov_cost, ov_est) = calculate_token_cost_micros(
        "custom-negotiated-model",
        &OpenCodeTokenBreakdown { input: 200_000, output: 50_000, ..Default::default() },
        Some(&ov),
    );
    assert!(!ov_est);
    assert_eq!(ov_cost, 400_000 + 200_000);

    // Unknown model returns estimated = true
    let (unk_cost, unk_est) = calculate_token_cost_micros(
        "future-unlisted-model-x",
        &OpenCodeTokenBreakdown { input: 1_000_000, ..Default::default() },
        None,
    );
    assert!(unk_est);
    assert_eq!(unk_cost, 3 * MICROS_PER_USD);
}

#[test]
fn allowance_ppm_windows_evaluation_debit_clamp_and_grace_retries() {
    // Normalized PPM equivalence: $1.50/$15 == $6.00/$60 == 100_000 PPM (10%)
    assert_eq!(compute_allowance_ppm(1_500_000, 15_000_000), 100_000);
    assert_eq!(compute_allowance_ppm(6_000_000, 60_000_000), 100_000);
    assert_eq!(compute_allowance_ppm(0, 15_000_000), 0);
    assert_eq!(compute_allowance_ppm(1, 15_000_000), 1);

    // Window bounds: Sunday 2026-12-06 23:59:59 UTC belongs to week starting Mon 2026-11-30
    let sun_ms = Utc.with_ymd_and_hms(2026, 12, 6, 23, 59, 59).unwrap().timestamp_millis();
    let mon_start = Utc.with_ymd_and_hms(2026, 11, 30, 0, 0, 0).unwrap().timestamp_millis();
    let next_mon = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap().timestamp_millis();
    assert_eq!(weekly_window_bounds_utc(sun_ms), (mon_start, next_mon));
    assert_eq!(weekly_window_bounds_utc(next_mon), (next_mon, next_mon + 7 * DAY_MS));

    let (r_start, r_end) = rolling_window_bounds(sun_ms);
    assert_eq!(r_end - r_start, ROLLING_WINDOW_DURATION_MS);

    // Monthly bounds: active period + period roll-forward
    let p_start = Utc.with_ymd_and_hms(2026, 11, 15, 0, 0, 0).unwrap().timestamp_millis();
    let p_end = p_start + 30 * DAY_MS;
    assert_eq!(monthly_window_bounds(p_start, p_end, p_start + DAY_MS), (p_start, p_end));
    assert_eq!(
        monthly_window_bounds(p_start, p_end, p_end + DAY_MS),
        (p_end, p_end + 30 * DAY_MS)
    );

    // Evaluate windows: OK case
    let now = 1_796_000_000_000;
    let ok_eval = evaluate_go_windows(
        50_000, now + 60_000,
        100_000, now + 3_600_000,
        200_000, now + DAY_MS,
        25_000, now,
    );
    assert!(ok_eval.allowed);
    assert!(ok_eval.limit_name.is_none());
    assert_eq!(ok_eval.windows.rolling.status, "ok");
    assert!((ok_eval.windows.rolling.percent - 25.0).abs() < 1e-6);

    // Rolling limit hit
    let roll_eval = evaluate_go_windows(
        ROLLING_WINDOW_CAP_PPM - 5_000, now + 45_100,
        195_000, now + DAY_MS,
        195_000, now + 10 * DAY_MS,
        10_000, now,
    );
    assert!(!roll_eval.allowed);
    assert_eq!(roll_eval.limit_name.as_deref(), Some("rolling"));
    assert_eq!(roll_eval.retry_after_secs, Some(46));
    assert_eq!(roll_eval.windows.rolling.status, "rate-limited");

    // Monthly takes precedence over weekly & rolling when all exceeded
    let month_eval = evaluate_go_windows(
        ROLLING_WINDOW_CAP_PPM, now + 10_000,
        WEEKLY_WINDOW_CAP_PPM, now + 100_000,
        MONTHLY_WINDOW_CAP_PPM, now + 500_000,
        1, now,
    );
    assert!(!month_eval.allowed);
    assert_eq!(month_eval.limit_name.as_deref(), Some("monthly"));
    assert_eq!(month_eval.retry_after_secs, Some(500));
    assert_eq!(PPM_SCALE, MONTHLY_WINDOW_CAP_PPM);

    // Non-negative debit clamping
    assert_eq!(clamp_non_negative_debit(500_000, 200_000), (200_000, 300_000));
    assert_eq!(clamp_non_negative_debit(150_000, 900_000), (150_000, 0));
    assert_eq!(clamp_non_negative_debit(0, 100_000), (0, 0));
    assert_eq!(clamp_non_negative_debit(-50, 100), (0, 0));

    // Grace retry schedule (+1d, +3d, +7d, None)
    assert_eq!(grace_retry_delay_ms(0), Some(DAY_MS));
    assert_eq!(grace_retry_delay_ms(1), Some(3 * DAY_MS));
    assert_eq!(grace_retry_delay_ms(2), Some(7 * DAY_MS));
    assert_eq!(grace_retry_delay_ms(3), None);
    assert_eq!(grace_retry_delay_ms(99), None);
}
