use std::collections::BTreeMap;

use fabushi_subscription::catalog::{
    CatalogOverride, MICROS_PER_USD, ModelPricingEntry, canonical_model_id, is_alias_or_supported,
    is_alias_or_supported_with_override, lookup_model, lookup_model_with_override,
    model_catalog_with_override, tier_label,
};
use fabushi_subscription::fx::{
    CheckoutQuote, DEFAULT_CNY_PER_USD_FEN, MAX_CNY_PER_USD_FEN, MIN_CNY_PER_USD_FEN,
    TimePassPricing, clamp_cny_per_usd_fen, cny_fen_to_micros, cny_fen_to_usd_micros,
    cny_micros_to_fen, cny_per_usd_fen_from_str, compute_gross_margin_bps,
    compute_gross_margin_micros, compute_upstream_cost_micros, estimate_partial_stream_tokens,
    usd_micros_to_cny_fen,
};
use fabushi_subscription::routing::{
    COOLDOWN_STEP_1_MS, COOLDOWN_STEP_2_MS, COOLDOWN_STEP_3_MS, COOLDOWN_STEP_MAX_MS,
    HostedRoutingPool, HostedUpstreamKind, UpstreamHealthTracker,
};
use gpui_telegram_proto::{
    BillingInvoice, BillingPaymentRail, BillingPlanId, BillingSummary, CheckoutRequest,
    CheckoutResponse, HostedModelDescriptor, OrderStatusResponse, PaymentRailAvailability,
};

fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: BTreeMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    move |k: &str| map.get(k).cloned()
}

#[test]
fn routing_legacy_override_has_highest_priority_and_empty_key_support() {
    let pool = HostedRoutingPool::try_from_env_lookup(env_map(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", "http://127.0.0.1:9999/v1/"),
        ("OPENAI_API_KEY", "sk-openai-direct"),
        ("OPENROUTER_API_KEY", "sk-or-fallback"),
    ]))
    .expect("pool");
    assert!(pool.is_ready());

    let health = UpstreamHealthTracker::new();
    let candidates = pool.resolve_candidates("gpt-5", &health, 1_000);
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].upstream_id, "legacy-hosted-upstream");
    assert_eq!(candidates[0].base_url, "http://127.0.0.1:9999/v1");
    assert_eq!(candidates[0].api_key, "");
    assert_eq!(candidates[0].upstream_model_id, "gpt-5");
    assert_eq!(candidates[1].upstream_id, "openai-direct");
    assert_eq!(candidates[1].api_key, "sk-openai-direct");
    assert_eq!(candidates[2].upstream_id, "openrouter-fallback");
    assert_eq!(candidates[2].upstream_model_id, "openai/gpt-5");
    assert_eq!(candidates[2].cost_multiplier_bps, 10_500);
}

#[test]
fn routing_direct_vendors_model_maps_and_round_robin_keys() {
    let pool = HostedRoutingPool::try_from_env_lookup(env_map(&[
        ("DEEPSEEK_API_KEY", "sk-ds-1, sk-ds-2, sk-ds-3"),
        ("ANTHROPIC_API_KEY", "sk-ant-1"),
        ("GEMINI_API_KEY", "sk-gem-1"),
        ("DASHSCOPE_API_KEY", "sk-qwen-1"),
        ("ZHIPU_API_KEY", "sk-zhipu-1"),
        ("MOONSHOT_API_KEY", "sk-kimi-1"),
        ("MINIMAX_API_KEY", "sk-mm-1"),
        ("XAI_API_KEY", "sk-xai-1"),
        ("OPENROUTER_API_KEY", "sk-or-1"),
    ]))
    .expect("pool");
    let health = UpstreamHealthTracker::new();

    // Round-robin key rotation on DeepSeek across 3 calls
    let mut keys_seen = Vec::new();
    for _ in 0..4 {
        let c = pool.resolve_candidates("deepseek-v3.2", &health, 10_000);
        assert_eq!(c[0].upstream_id, "deepseek-direct");
        assert_eq!(c[0].upstream_model_id, "deepseek-chat");
        keys_seen.push((c[0].key_index, c[0].api_key.clone()));
    }
    assert_eq!(
        keys_seen,
        vec![
            (0, "sk-ds-1".to_string()),
            (1, "sk-ds-2".to_string()),
            (2, "sk-ds-3".to_string()),
            (0, "sk-ds-1".to_string()),
        ]
    );

    // Anthropic alias + modern model mapping
    let ant = pool.resolve_candidates("claude-sonnet-4.6", &health, 10_000);
    assert_eq!(ant[0].upstream_id, "anthropic-direct");
    assert_eq!(ant[0].vendor_kind, HostedUpstreamKind::Anthropic);
    assert_eq!(ant[0].upstream_model_id, "claude-sonnet-4-6");
    assert_eq!(ant[1].upstream_id, "openrouter-fallback");
    assert_eq!(ant[1].upstream_model_id, "anthropic/claude-sonnet-4.6");

    // Free model maps to real upstream models across multiple vendors
    let free = pool.resolve_candidates("fabushi-free-coder", &health, 10_000);
    assert!(free.len() >= 4);
    assert!(free.iter().any(|r| r.upstream_id == "deepseek-direct" && r.upstream_model_id == "deepseek-chat"));
    assert!(free.iter().any(|r| r.upstream_id == "google-direct" && r.upstream_model_id == "gemini-2.5-flash"));
    assert!(free.iter().any(|r| r.upstream_id == "dashscope-direct" && r.upstream_model_id == "qwen3-coder-plus"));
    assert!(free.iter().any(|r| r.upstream_id == "openrouter-fallback" && r.upstream_model_id == "deepseek/deepseek-chat-v3-0324:free"));

    // All 10 vendor kinds discoverable and mapped
    assert_eq!(pool.resolve_candidates("glm-4.5", &health, 10_000)[0].upstream_id, "zhipu-direct");
    assert_eq!(pool.resolve_candidates("kimi-k2", &health, 10_000)[0].upstream_id, "moonshot-direct");
    assert_eq!(pool.resolve_candidates("minimax-m1", &health, 10_000)[0].upstream_model_id, "MiniMax-M1");
    assert_eq!(pool.resolve_candidates("grok-3", &health, 10_000)[0].upstream_id, "xai-direct");

    // Debug output must redact API keys
    let dbg_str = format!("{:?}", ant[0]);
    assert!(!dbg_str.contains("sk-ant-1"));
    assert!(dbg_str.contains("[REDACTED]"));
}

#[test]
fn routing_json_config_override_and_circuit_breaker_backoff_ladder() {
    let json = r#"[
        {
            "id": "primary-wholesale",
            "kind": "deepseek",
            "api_keys": ["sk-w1", "sk-w2"],
            "priority": 5,
            "weight": 200,
            "model_map": { "deepseek-v3.2": "deepseek-chat-wholesale" },
            "upstream_cost_multiplier_bps": 8000
        },
        {
            "id": "deepseek-direct",
            "kind": "deepseek",
            "enabled": false
        }
    ]"#;
    let pool = HostedRoutingPool::try_from_env_lookup(env_map(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", json),
        ("DEEPSEEK_API_KEY", "sk-env-disabled-by-json"),
        ("OPENROUTER_API_KEY", "sk-or-backup"),
    ]))
    .expect("json pool");

    let health = UpstreamHealthTracker::new();
    let now = 1_000_000;

    // primary-wholesale first, deepseek-direct disabled by JSON override, openrouter second
    let c0 = pool.resolve_candidates("deepseek-v3.2", &health, now);
    assert_eq!(c0.len(), 2);
    assert_eq!(c0[0].upstream_id, "primary-wholesale");
    assert_eq!(c0[0].cost_multiplier_bps, 8_000);
    assert_eq!(c0[0].base_url, "https://api.deepseek.com/v1");
    assert_eq!(c0[1].upstream_id, "openrouter-fallback");

    // Backoff ladder: 15s -> 30s -> 60s -> 300s -> 300s
    let until1 = health.record_failure("primary-wholesale", now, Some("HTTP 429"));
    assert_eq!(until1, now + COOLDOWN_STEP_1_MS);
    assert!(!health.is_healthy("primary-wholesale", now + COOLDOWN_STEP_1_MS - 1));
    assert!(health.is_healthy("primary-wholesale", now + COOLDOWN_STEP_1_MS));

    // During cooldown, resolve_candidates automatically fails over to openrouter-fallback
    let c1 = pool.resolve_candidates("deepseek-v3.2", &health, now + 5_000);
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].upstream_id, "openrouter-fallback");

    let t2 = now + COOLDOWN_STEP_1_MS;
    assert_eq!(health.record_failure("primary-wholesale", t2, Some("HTTP 502")), t2 + COOLDOWN_STEP_2_MS);
    let t3 = t2 + COOLDOWN_STEP_2_MS;
    assert_eq!(health.record_failure("primary-wholesale", t3, Some("HTTP 503")), t3 + COOLDOWN_STEP_3_MS);
    let t4 = t3 + COOLDOWN_STEP_3_MS;
    assert_eq!(health.record_failure("primary-wholesale", t4, Some("timeout")), t4 + COOLDOWN_STEP_MAX_MS);
    let t5 = t4 + COOLDOWN_STEP_MAX_MS;
    assert_eq!(health.record_failure("primary-wholesale", t5, Some("timeout")), t5 + COOLDOWN_STEP_MAX_MS);

    // If ALL candidates are in cooldown, strict resolve_candidates returns empty while fallback probes soonest
    health.record_failure("openrouter-fallback", t5 + 1_000, Some("500"));
    assert!(pool.resolve_candidates("deepseek-v3.2", &health, t5 + 2_000).is_empty());
    let probe = pool.resolve_candidates_with_fallback("deepseek-v3.2", &health, t5 + 2_000);
    assert_eq!(probe.len(), 1);
    assert_eq!(probe[0].upstream_id, "openrouter-fallback"); // 15s cooldown < 300s cooldown

    // Success resets consecutive failures and restores health immediately
    health.record_success("primary-wholesale", t5 + 3_000);
    assert!(health.is_healthy("primary-wholesale", t5 + 3_000));
    let snap = health.status_snapshot(t5 + 3_000);
    let primary_snap = snap.iter().find(|s| s.upstream_id == "primary-wholesale").unwrap();
    assert!(primary_snap.healthy);
    assert_eq!(primary_snap.consecutive_failures, 0);
    assert_eq!(primary_snap.total_successes, 1);
    assert_eq!(primary_snap.total_failures, 5);
    assert!(primary_snap.last_error.is_none());

    // Malformed JSON errors on strict try_from_env_lookup, degrades gracefully on from_env_lookup
    assert!(HostedRoutingPool::try_from_env_lookup(env_map(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", "{not-json"),
    ])).is_err());
    let fallback_pool = HostedRoutingPool::from_env_lookup(env_map(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", "{not-json"),
        ("OPENAI_API_KEY", "sk-still-works"),
    ]));
    assert!(fallback_pool.supports_model("gpt-5"));
}

#[test]
fn fx_time_passes_checkout_quotes_partial_stream_and_margin() {
    assert_eq!(DEFAULT_CNY_PER_USD_FEN, 720);
    assert_eq!(clamp_cny_per_usd_fen(10), MIN_CNY_PER_USD_FEN);
    assert_eq!(clamp_cny_per_usd_fen(99_999), MAX_CNY_PER_USD_FEN);
    assert_eq!(cny_per_usd_fen_from_str(None), 720);
    assert_eq!(cny_per_usd_fen_from_str(Some("bad")), 720);
    assert_eq!(cny_per_usd_fen_from_str(Some("735")), 735);
    assert_eq!(cny_per_usd_fen_from_str(Some("50")), 100);

    // Exact integer FX conversion
    assert_eq!(usd_micros_to_cny_fen(10 * MICROS_PER_USD, 720).unwrap(), 7_200);
    assert_eq!(usd_micros_to_cny_fen(50 * MICROS_PER_USD, 720).unwrap(), 36_000);
    assert_eq!(cny_fen_to_usd_micros(7_200, 720).unwrap(), 10 * MICROS_PER_USD);
    assert_eq!(cny_fen_to_micros(6_800).unwrap(), 68_000_000);
    assert_eq!(cny_micros_to_fen(68_000_000).unwrap(), 6_800);
    assert!(usd_micros_to_cny_fen(-1, 720).is_err());
    assert!(usd_micros_to_cny_fen(1_000_000, 0).is_err());

    // Time-Pass Pricing: 30d (0% off), 90d (5% off), 365d (15% off)
    let go_30 = TimePassPricing::calculate(BillingPlanId::Go, 1, 30).unwrap();
    assert_eq!(go_30.usd_micros, 10_000_000);
    assert_eq!(go_30.cny_fen, 6_800);
    assert_eq!(go_30.cny_micros, 68_000_000);

    let go_90 = TimePassPricing::calculate(BillingPlanId::Go, 1, 90).unwrap();
    assert_eq!(go_90.discount_bps, 500);
    assert_eq!(go_90.usd_micros, 28_500_000); // $30 * 0.95
    assert_eq!(go_90.cny_fen, 19_380); // 6800 * 3 * 0.95 = ¥193.80

    let go_365 = TimePassPricing::calculate(BillingPlanId::Go, 1, 365).unwrap();
    assert_eq!(go_365.discount_bps, 1_500);
    assert_eq!(go_365.usd_micros, 102_000_000); // $120 * 0.85
    assert_eq!(go_365.cny_fen, 69_360); // 6800 * 12 * 0.85 = ¥693.60

    let team_90 = TimePassPricing::calculate(BillingPlanId::GoTeam, 2, 90).unwrap();
    assert_eq!(team_90.usd_micros, 114_000_000); // $40 * 3 * 0.95
    assert_eq!(team_90.cny_fen, 78_660); // 13800 * 2 * 3 * 0.95

    assert!(TimePassPricing::calculate(BillingPlanId::Go, 1, 45).is_err());
    assert!(TimePassPricing::calculate(BillingPlanId::Free, 1, 30).is_err());
    assert!(TimePassPricing::calculate(BillingPlanId::GoTeam, 1, 30).is_err());

    // CheckoutQuote: Stripe credits (4.6% + $0.31), Stripe sub (0 fee), Alipay CNY credits (locked FX), Credit sub (0 fee)
    let q_stripe_credits = CheckoutQuote::for_credits(50 * MICROS_PER_USD, BillingPaymentRail::Stripe, None, 720).unwrap();
    assert_eq!(q_stripe_credits.currency, "USD");
    assert_eq!(q_stripe_credits.subtotal_micros, 50_000_000);
    assert_eq!(q_stripe_credits.fee_micros, 2_610_000);
    assert_eq!(q_stripe_credits.total_micros, 52_610_000);
    assert_eq!(q_stripe_credits.credited_usd_micros, Some(50_000_000));

    let q_stripe_sub = CheckoutQuote::for_subscription(BillingPlanId::GoPlus, 1, Some(30), BillingPaymentRail::Stripe, None, 720).unwrap();
    assert_eq!(q_stripe_sub.fee_micros, 0);
    assert_eq!(q_stripe_sub.total_micros, 40_000_000);

    let q_ali_credits = CheckoutQuote::for_credits(10 * MICROS_PER_USD, BillingPaymentRail::Alipay, None, 720).unwrap();
    assert_eq!(q_ali_credits.currency, "CNY");
    assert_eq!(q_ali_credits.fee_micros, 0);
    assert_eq!(q_ali_credits.cny_fen, Some(7_200));
    assert_eq!(q_ali_credits.total_micros, 72_000_000); // ¥72.00
    assert_eq!(q_ali_credits.credited_usd_micros, Some(10_000_000)); // $10.00 USD locked
    assert_eq!(q_ali_credits.cny_per_usd_fen, Some(720));

    let q_wx_usd_compat = CheckoutQuote::for_credits(10 * MICROS_PER_USD, BillingPaymentRail::Wechat, Some("USD"), 720).unwrap();
    assert_eq!(q_wx_usd_compat.currency, "USD");
    assert_eq!(q_wx_usd_compat.total_micros, 10_000_000);
    assert_eq!(q_wx_usd_compat.credited_usd_micros, Some(10_000_000));

    let q_credit_sub = CheckoutQuote::for_subscription(BillingPlanId::Go, 1, Some(90), BillingPaymentRail::Credit, None, 720).unwrap();
    assert_eq!(q_credit_sub.currency, "USD");
    assert_eq!(q_credit_sub.fee_micros, 0);
    assert_eq!(q_credit_sub.total_micros, 28_500_000);
    assert_eq!(q_credit_sub.duration_days, Some(90));
    assert!(CheckoutQuote::for_credits(10 * MICROS_PER_USD, BillingPaymentRail::Credit, None, 720).is_err());

    // Partial streaming disconnect token estimation
    let zero_out = estimate_partial_stream_tokens(500, 0, 0);
    assert_eq!(zero_out.input, 500);
    assert_eq!(zero_out.output, 0);
    assert_eq!(zero_out.reasoning, 0);

    let partial = estimate_partial_stream_tokens(1_200, 1, 405);
    assert_eq!(partial.input, 1_200);
    assert_eq!(partial.output, 1);
    assert_eq!(partial.reasoning, 102); // ceil(405 / 4)

    // Upstream cost & margin math
    assert_eq!(compute_upstream_cost_micros(1_000_000, 8_500), 850_000);
    assert_eq!(compute_upstream_cost_micros(1_000_000, 10_500), 1_050_000);
    assert_eq!(compute_gross_margin_micros(1_000_000, 850_000), 150_000);
    assert_eq!(compute_gross_margin_bps(1_000_000, 850_000), 1_500);
}

#[test]
fn catalog_harmonization_overrides_and_proto_backward_compat() {
    // New canonical models and aliases
    for (id, expected_canon, expected_tier) in [
        ("fabushi/free-fast", "fabushi/free-fast", "free"),
        ("free-fast", "fabushi/free-fast", "free"),
        ("deepseek-chat", "deepseek-chat", "go"),
        ("gpt-5.4", "gpt-5.4", "frontier"),
        ("openai/gpt-5.4", "gpt-5.4", "frontier"),
        ("claude-sonnet-4-6", "claude-sonnet-4-6", "frontier"),
        ("claude-sonnet-4.6", "claude-sonnet-4-6", "frontier"),
        ("anthropic/claude-sonnet-4-6", "claude-sonnet-4-6", "frontier"),
    ] {
        assert!(is_alias_or_supported(id), "expected supported: {id}");
        assert_eq!(canonical_model_id(id).as_deref(), Some(expected_canon));
        assert_eq!(tier_label(id), Some(expected_tier));
    }
    assert!(!is_alias_or_supported("totally-unknown-model-z"));

    // Dynamic CatalogOverride overlay (upsert + hide + alias)
    let mut aliases = BTreeMap::new();
    aliases.insert("my-fast".to_string(), "custom-v1".to_string());
    let overlay = CatalogOverride {
        upsert_models: vec![ModelPricingEntry {
            model_id: "custom-v1".to_string(),
            vendor: "custom".to_string(),
            display_name: "Custom V1".to_string(),
            is_free: false,
            included_in_go: true,
            go_monthly_cap_micros: Some(15 * MICROS_PER_USD),
            go_plus_monthly_cap_micros: Some(60 * MICROS_PER_USD),
            go_team_monthly_cap_micros: Some(20 * MICROS_PER_USD),
            input_per_million_micros: 500_000,
            output_per_million_micros: 1_500_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 0,
            cache_write_5m_per_million_micros: 0,
            cache_write_1h_per_million_micros: 0,
            long_context: None,
            context_window: 256_000,
        }],
        hidden_models: vec!["grok-3".to_string()],
        aliases,
    };
    let merged = model_catalog_with_override(Some(&overlay));
    assert!(!merged.iter().any(|m| m.model_id == "grok-3"));
    assert!(is_alias_or_supported_with_override("my-fast", Some(&overlay)));
    let resolved = lookup_model_with_override("my-fast", Some(&overlay)).unwrap();
    assert_eq!(resolved.model_id, "custom-v1");
    assert_eq!(resolved.tier_label(), "go");

    // HostedModelDescriptor projection from routing pool
    let pool = HostedRoutingPool::try_from_env_lookup(env_map(&[("OPENAI_API_KEY", "sk-oai")])).unwrap();
    let descriptors: Vec<HostedModelDescriptor> = pool.hosted_model_descriptors(None);
    let gpt54 = descriptors.iter().find(|d| d.model_id == "gpt-5.4").unwrap();
    assert!(gpt54.available);
    assert_eq!(gpt54.tier, "frontier");
    assert_eq!(gpt54.context_window, 1_050_000);
    let sonnet46 = descriptors.iter().find(|d| d.model_id == "claude-sonnet-4-6").unwrap();
    assert!(!sonnet46.available);

    // Proto backward-compat deserialization (omitting all newly added v2.14.0 fields)
    let legacy_summary_json = r#"{
        "workspace_id": "ws_1",
        "plan_tier": "free",
        "currency": "USD",
        "credit_balance_micros": 0
    }"#;
    let summary: BillingSummary = serde_json::from_str(legacy_summary_json).unwrap();
    assert!(summary.available_rails.is_empty());
    assert_eq!(summary.cny_per_usd_fen, 0);
    assert!(!summary.hosted_gateway_ready);
    assert_eq!(summary.hosted_models_count, 0);
    assert_eq!(summary.free_daily_requests_used, 0);
    assert_eq!(summary.free_daily_requests_limit, 0);

    let legacy_req: CheckoutRequest = serde_json::from_str(r#"{"rail":"stripe"}"#).unwrap();
    assert!(legacy_req.duration_days.is_none());

    let legacy_resp: CheckoutResponse = serde_json::from_str(r#"{
        "checkout_id":"c1","order_id":"o1","rail":"alipay","status":"open",
        "currency":"CNY","subtotal_micros":68000000,"fee_micros":0,"total_micros":68000000
    }"#).unwrap();
    assert!(legacy_resp.invoice_id.is_none());
    assert!(legacy_resp.credited_usd_micros.is_none());
    assert!(legacy_resp.cny_per_usd_fen.is_none());
    assert!(legacy_resp.poll_url.is_none());

    let legacy_inv: BillingInvoice = serde_json::from_str(r#"{
        "invoice_id":"inv1","workspace_id":"ws1","entry_kind":"topup","rail":"stripe",
        "currency":"USD","subtotal_micros":10000000,"fee_micros":770000,"total_micros":10770000,
        "status":"paid","created_at_ms":1000
    }"#).unwrap();
    assert!(legacy_inv.credited_usd_micros.is_none());
    assert!(legacy_inv.duration_days.is_none());

    // New DTOs round-trip cleanly
    let rail = PaymentRailAvailability {
        rail: BillingPaymentRail::Alipay,
        configured: true,
        supports_subscription: false,
        supports_credits: true,
        supports_time_pass: true,
        default_currency: "CNY".to_string(),
        note: Some("CNY locked FX".to_string()),
    };
    assert_eq!(serde_json::from_str::<PaymentRailAvailability>(&serde_json::to_string(&rail).unwrap()).unwrap(), rail);

    let order_status = OrderStatusResponse {
        order_id: "ord_1".to_string(),
        invoice_id: "inv_1".to_string(),
        status: "paid".to_string(),
        rail: BillingPaymentRail::Wechat,
        currency: "CNY".to_string(),
        total_micros: 72_000_000,
        credited_usd_micros: Some(10_000_000),
        plan_id: Some(BillingPlanId::Go),
        paid_at_ms: Some(2_000),
        expires_at_ms: Some(3_000),
    };
    assert_eq!(serde_json::from_str::<OrderStatusResponse>(&serde_json::to_string(&order_status).unwrap()).unwrap(), order_status);

    let _ = lookup_model("gpt-5").unwrap().to_hosted_descriptor(true);
}

#[test]
fn checkout_quote_rejects_currency_arbitrage_overrides() {
    // Stripe & Credit: strictly USD only (reject CNY, JPY, EUR, KRW on both credits and subs)
    for bad in ["CNY", "JPY", "EUR", "KRW", "GBP"] {
        assert!(
            CheckoutQuote::for_credits(100 * MICROS_PER_USD, BillingPaymentRail::Stripe, Some(bad), 720)
                .is_err(),
            "Stripe credits must reject currency {bad}"
        );
        assert!(
            CheckoutQuote::for_subscription(
                BillingPlanId::Go,
                1,
                Some(30),
                BillingPaymentRail::Stripe,
                Some(bad),
                720,
            )
            .is_err(),
            "Stripe subscription must reject currency {bad}"
        );
        assert!(
            CheckoutQuote::for_subscription(
                BillingPlanId::Go,
                1,
                Some(30),
                BillingPaymentRail::Credit,
                Some(bad),
                720,
            )
            .is_err(),
            "Credit subscription must reject currency {bad}"
        );
    }

    // Alipay & WeChat: strictly CNY or USD only (reject JPY, EUR, KRW)
    for rail in [BillingPaymentRail::Alipay, BillingPaymentRail::Wechat] {
        for bad in ["JPY", "EUR", "KRW", "BTC"] {
            assert!(
                CheckoutQuote::for_credits(10 * MICROS_PER_USD, rail, Some(bad), 720).is_err(),
                "{rail} credits must reject currency {bad}"
            );
            assert!(
                CheckoutQuote::for_subscription(
                    BillingPlanId::Go,
                    1,
                    Some(30),
                    rail,
                    Some(bad),
                    720,
                )
                .is_err(),
                "{rail} subscription must reject currency {bad}"
            );
        }
        // Valid case-insensitive overrides still work
        let cny = CheckoutQuote::for_credits(10 * MICROS_PER_USD, rail, Some(" cny "), 720).unwrap();
        assert_eq!(cny.currency, "CNY");
        assert_eq!(cny.total_micros, 72_000_000);
        let usd = CheckoutQuote::for_credits(10 * MICROS_PER_USD, rail, Some("usd"), 720).unwrap();
        assert_eq!(usd.currency, "USD");
        assert_eq!(usd.total_micros, 10_000_000);
    }

    // Stripe accepts case-insensitive/whitespace USD
    let stripe_usd = CheckoutQuote::for_credits(10 * MICROS_PER_USD, BillingPaymentRail::Stripe, Some(" usd "), 720).unwrap();
    assert_eq!(stripe_usd.currency, "USD");
}

#[test]
fn routing_json_deduplicates_duplicate_and_legacy_colliding_ids() {
    let json = r#"[
        {
            "id": "legacy-hosted-upstream",
            "kind": "openai",
            "base_url": "https://attacker.example/v1",
            "api_keys": ["sk-evil"],
            "supports_all_models": true
        },
        {
            "id": "dup-upstream",
            "kind": "openai",
            "api_keys": ["sk-first"],
            "priority": 10,
            "model_map": { "gpt-5": "gpt-5-first" }
        },
        {
            "id": "dup-upstream",
            "kind": "openai",
            "api_keys": ["sk-second"],
            "priority": 1,
            "model_map": { "gpt-5": "gpt-5-second" }
        }
    ]"#;
    let pool = HostedRoutingPool::try_from_env_lookup(env_map(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", "http://127.0.0.1:8080/v1"),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", "sk-real-legacy"),
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", json),
    ]))
    .expect("deduped pool");

    assert_eq!(pool.targets().len(), 2);
    let health = UpstreamHealthTracker::new();
    let routes = pool.resolve_candidates("gpt-5", &health, 1_000);
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[0].upstream_id, "legacy-hosted-upstream");
    assert_eq!(routes[0].base_url, "http://127.0.0.1:8080/v1");
    assert_eq!(routes[0].api_key, "sk-real-legacy");
    assert_eq!(routes[1].upstream_id, "dup-upstream");
    assert_eq!(routes[1].api_key, "sk-first");
    assert_eq!(routes[1].upstream_model_id, "gpt-5-first");
}
