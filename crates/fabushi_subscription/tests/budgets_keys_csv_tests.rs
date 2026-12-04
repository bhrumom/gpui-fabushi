use chrono::{TimeZone, Utc};
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::api_keys::{
    API_KEY_PREFIX, check_api_key_access, extract_api_key_prefix, generate_scoped_api_key,
    hash_api_key, is_valid_api_key_format, verify_api_key_hash,
};
use fabushi_subscription::budgets::{
    BudgetActorContext, billing_source_counts_toward_budget, evaluate_budgets,
    month_window_bounds_utc, policy_matches_actor, policy_matches_model,
};
use fabushi_subscription::csv_export::{USAGE_CSV_HEADER, csv_escape_field, format_usage_csv};
use gpui_telegram_proto::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, BillingUsageExportRow,
    BudgetAudienceType, BudgetCoverage, BudgetPer, BudgetPolicy, BudgetScope, ScopedApiKey,
};

fn base_policy(id: &str, audience: BudgetAudienceType, limit: i64) -> BudgetPolicy {
    BudgetPolicy {
        policy_id: id.to_string(),
        workspace_id: "ws_1".to_string(),
        audience_type: audience,
        audience_targets: vec![],
        scope: BudgetScope::Each,
        per: BudgetPer::Set,
        coverage: BudgetCoverage::All,
        models: vec![],
        vendors: vec![],
        input_price_floor_micros: None,
        monthly_limit_micros: limit,
        enabled: true,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    }
}

#[test]
fn month_bounds_and_billing_source_counting() {
    // December -> January year rollover
    let dec = Utc.with_ymd_and_hms(2026, 12, 19, 14, 30, 0).unwrap().timestamp_millis();
    let dec1 = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap().timestamp_millis();
    let jan1 = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap().timestamp_millis();
    assert_eq!(month_window_bounds_utc(dec), (dec1, jan1));

    // Free and within-plan Go do NOT count; extra usage, balance, BYOK DO count
    assert!(!billing_source_counts_toward_budget("free", false));
    assert!(!billing_source_counts_toward_budget("free", true));
    assert!(!billing_source_counts_toward_budget("go", false));
    assert!(!billing_source_counts_toward_budget("go-plus", false));
    assert!(!billing_source_counts_toward_budget("go-team", false));
    assert!(billing_source_counts_toward_budget("go", true));
    assert!(billing_source_counts_toward_budget("go-plus", true));
    assert!(billing_source_counts_toward_budget("balance", false));
    assert!(billing_source_counts_toward_budget("byok", false));
}

#[test]
fn budget_audience_model_matching_and_strictest_violation() {
    let member = BudgetActorContext {
        workspace_id: "ws_1".to_string(),
        user_id: 42,
        is_service_account: false,
        member_tags: vec!["eng".to_string(), "ml".to_string()],
        model_id: "claude-opus-4.5".to_string(),
        vendor: "anthropic".to_string(),
        input_price_per_million_micros: 15_000_000,
    };
    let svc = BudgetActorContext {
        workspace_id: "ws_1".to_string(),
        user_id: 99,
        is_service_account: true,
        member_tags: vec![],
        model_id: "gpt-5".to_string(),
        vendor: "openai".to_string(),
        input_price_per_million_micros: 1_250_000,
    };

    // Audience matching across all 6 audience types
    assert!(policy_matches_actor(&base_policy("p1", BudgetAudienceType::Workspace, 10), &member));
    assert!(policy_matches_actor(&base_policy("p1", BudgetAudienceType::Workspace, 10), &svc));
    assert!(policy_matches_actor(&base_policy("p2", BudgetAudienceType::AllMembers, 10), &member));
    assert!(!policy_matches_actor(&base_policy("p2", BudgetAudienceType::AllMembers, 10), &svc));
    assert!(!policy_matches_actor(
        &base_policy("p3", BudgetAudienceType::AllServiceAccounts, 10),
        &member
    ));
    assert!(policy_matches_actor(
        &base_policy("p3", BudgetAudienceType::AllServiceAccounts, 10),
        &svc
    ));

    let mut tagged = base_policy("p4", BudgetAudienceType::Tagged, 10);
    tagged.audience_targets = vec!["ML".to_string()];
    assert!(policy_matches_actor(&tagged, &member));
    assert!(!policy_matches_actor(&tagged, &svc));

    let mut specific_member = base_policy("p5", BudgetAudienceType::Members, 10);
    specific_member.audience_targets = vec!["42".to_string()];
    assert!(policy_matches_actor(&specific_member, &member));
    assert!(!policy_matches_actor(&specific_member, &svc));

    let mut specific_svc = base_policy("p6", BudgetAudienceType::ServiceAccounts, 10);
    specific_svc.audience_targets = vec!["99".to_string()];
    assert!(!policy_matches_actor(&specific_svc, &member));
    assert!(policy_matches_actor(&specific_svc, &svc));

    // Model coverage: vendor + price floor
    let mut expensive_anthropic = base_policy("p_model", BudgetAudienceType::Workspace, 20_000_000);
    expensive_anthropic.coverage = BudgetCoverage::Models;
    expensive_anthropic.vendors = vec!["anthropic".to_string()];
    expensive_anthropic.input_price_floor_micros = Some(10_000_000);
    assert!(policy_matches_model(&expensive_anthropic, "claude-opus-4.5", "anthropic", 15_000_000));
    assert!(!policy_matches_model(&expensive_anthropic, "claude-haiku-4.5", "anthropic", 1_000_000));
    assert!(!policy_matches_model(&expensive_anthropic, "gpt-5", "openai", 15_000_000));

    // Overlapping policies: combined workspace ($100, spent $98) vs per-member per-model ($20, spent $19.50)
    let mut ws_policy = base_policy("pol_ws", BudgetAudienceType::Workspace, 100_000_000);
    ws_policy.scope = BudgetScope::Combined;
    ws_policy.per = BudgetPer::Set;

    let mut member_model_policy = base_policy("pol_mem_mod", BudgetAudienceType::AllMembers, 20_000_000);
    member_model_policy.scope = BudgetScope::Each;
    member_model_policy.per = BudgetPer::Model;

    let now_ms = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap().timestamp_millis();
    let eval = evaluate_budgets(
        &[ws_policy, member_model_policy],
        &member,
        now_ms,
        3_000_000,
        |_pol, key| match key.policy_id.as_str() {
            "pol_ws" => {
                assert_eq!(key.actor_user_id, None);
                assert_eq!(key.model_id, None);
                98_000_000 // $2 remaining
            }
            "pol_mem_mod" => {
                assert_eq!(key.actor_user_id, Some(42));
                assert_eq!(key.model_id.as_deref(), Some("claude-opus-4.5"));
                19_500_000 // $0.50 remaining -> stricter!
            }
            _ => 0,
        },
    );
    assert!(!eval.allowed);
    assert_eq!(eval.summaries.len(), 2);
    let viol = eval.violation.expect("strictest violation");
    assert_eq!(viol.policy_id, "pol_mem_mod");
    assert_eq!(viol.remaining_micros, 500_000);
    assert_eq!(viol.resets_at, "2027-01-01T00:00:00Z");
}

#[test]
fn api_keys_generation_hashing_and_scope_matrix() {
    let generated = generate_scoped_api_key().expect("generate key");
    assert!(generated.full_key.starts_with(API_KEY_PREFIX));
    assert!(is_valid_api_key_format(&generated.full_key));
    assert_eq!(
        extract_api_key_prefix(&generated.full_key).as_deref(),
        Some(generated.key_prefix.as_str())
    );
    assert_eq!(hash_api_key(&generated.full_key), generated.key_hash);
    assert!(verify_api_key_hash(&generated.full_key, &generated.key_hash));
    assert!(!verify_api_key_hash(&format!("{}x", generated.full_key), &generated.key_hash));
    assert!(!verify_api_key_hash(&generated.full_key, "not-hex"));
    assert!(!is_valid_api_key_format("oc_sk_123456789012_abcdef"));
    assert!(!is_valid_api_key_format("fb_sk_short_01234567890123456789012345678901"));

    let mut key = ScopedApiKey {
        key_id: "key_1".to_string(),
        workspace_id: "ws_1".to_string(),
        owner_user_id: 7,
        account_kind: ApiKeyAccountKind::ServiceAccount,
        name: "CI Key".to_string(),
        key_prefix: generated.key_prefix,
        permission_level: ApiKeyPermissionLevel::ReadOnly,
        scopes: vec![],
        expires_at_ms: Some(2_000_000),
        revoked_at_ms: None,
        last_used_at_ms: None,
        created_at_ms: 1_000_000,
        secret_once: None,
    };

    // ReadOnly permits only ModelsRead & UsageRead
    assert!(check_api_key_access(&key, ApiKeyResourceScope::ModelsRead, 1_500_000).is_ok());
    assert!(check_api_key_access(&key, ApiKeyResourceScope::UsageRead, 1_500_000).is_ok());
    assert_eq!(
        check_api_key_access(&key, ApiKeyResourceScope::ModelsRequest, 1_500_000),
        Err(SubscriptionError::InsufficientScope {
            required: "models:request".to_string()
        })
    );

    // Restricted checks exact scopes list
    key.permission_level = ApiKeyPermissionLevel::Restricted;
    key.scopes = vec![ApiKeyResourceScope::ModelsRequest, ApiKeyResourceScope::Billing];
    assert!(check_api_key_access(&key, ApiKeyResourceScope::ModelsRequest, 1_500_000).is_ok());
    assert!(check_api_key_access(&key, ApiKeyResourceScope::Billing, 1_500_000).is_ok());
    assert!(check_api_key_access(&key, ApiKeyResourceScope::Budgets, 1_500_000).is_err());

    // All grants every scope while active
    key.permission_level = ApiKeyPermissionLevel::All;
    assert!(check_api_key_access(&key, ApiKeyResourceScope::Members, 1_500_000).is_ok());

    // Expiration boundary (now == exp -> expired)
    assert_eq!(
        check_api_key_access(&key, ApiKeyResourceScope::ModelsRead, 2_000_000),
        Err(SubscriptionError::ApiKeyExpired { expired_at_ms: 2_000_000 })
    );

    // Revocation takes precedence
    key.revoked_at_ms = Some(1_200_000);
    assert_eq!(
        check_api_key_access(&key, ApiKeyResourceScope::ModelsRead, 1_500_000),
        Err(SubscriptionError::ApiKeyRevoked)
    );
}

#[test]
fn csv_export_rfc4180_quoting_and_headers() {
    assert_eq!(csv_escape_field("plain"), "plain");
    assert_eq!(csv_escape_field("a,b"), "\"a,b\"");
    assert_eq!(csv_escape_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    assert_eq!(csv_escape_field("line1\nline2"), "\"line1\nline2\"");

    let rows = vec![BillingUsageExportRow {
        event_id: "evt_1".to_string(),
        timestamp_rfc3339: "2026-12-04T11:00:00Z".to_string(),
        workspace_id: "ws, \"alpha\"".to_string(),
        user_id: 42,
        api_key_id: Some("key_1".to_string()),
        session_id: None,
        provider_id: "fabushi".to_string(),
        model_id: "claude-sonnet-4.5".to_string(),
        billing_source: "balance".to_string(),
        input_tokens: 1000,
        output_tokens: 500,
        reasoning_tokens: 0,
        cache_read_tokens: 200,
        cache_write_5m_tokens: 0,
        cache_write_1h_tokens: 0,
        list_cost_micros: 10_560,
        charged_micros: 10_560,
        allowance_ppm: 0,
        ttft_ms: Some(320),
        duration_ms: Some(1450),
    }];

    let csv = format_usage_csv(&rows);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], USAGE_CSV_HEADER);
    assert!(lines[1].contains("\"ws, \"\"alpha\"\"\""));
    assert!(lines[1].ends_with(",10560,10560,0,320,1450"));
}
