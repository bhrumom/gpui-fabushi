use chrono::{DateTime, Datelike, NaiveDate};
use gpui_telegram_proto::{
    BudgetAudienceType, BudgetCoverage, BudgetPer, BudgetPolicy, BudgetScope, BudgetUsageSummary,
};

use crate::allowance::format_rfc3339_utc;

/// Returns `(month_start_ms, next_month_start_ms)` for the UTC calendar month containing `now_ms`.
///
/// Budgets always reset on the 1st of the next calendar month at `00:00:00 UTC`.
pub fn month_window_bounds_utc(now_ms: i64) -> (i64, i64) {
    let dt = DateTime::from_timestamp_millis(now_ms).unwrap_or(DateTime::UNIX_EPOCH);
    let year = dt.year();
    let month = dt.month();
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start_ms = NaiveDate::from_ymd_opt(year, month, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| ndt.and_utc().timestamp_millis())
        .unwrap_or(0);
    let end_ms = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| ndt.and_utc().timestamp_millis())
        .unwrap_or(start_ms);
    (start_ms, end_ms)
}

/// Returns whether spend from `source` counts toward monthly USD workspace budgets.
///
/// - Free tier models and within-plan Go usage do NOT count (`false`).
/// - Prepaid credit/balance spend, Go Extra Usage overflow, and priced BYOK usage DO count (`true`).
pub fn billing_source_counts_toward_budget(source: &str, is_extra_usage: bool) -> bool {
    match source.trim().to_ascii_lowercase().as_str() {
        "free" => false,
        "go" | "go-plus" | "go_plus" | "go-team" | "go_team" => is_extra_usage,
        "balance" | "credits" | "byok" => true,
        _ => is_extra_usage,
    }
}

/// Request actor & target model attributes evaluated against workspace budget policies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetActorContext {
    pub workspace_id: String,
    pub user_id: u64,
    pub is_service_account: bool,
    pub member_tags: Vec<String>,
    pub model_id: String,
    pub vendor: String,
    pub input_price_per_million_micros: i64,
}

/// Lookup key passed to callers to resolve accumulated monthly spend for a matched policy bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BudgetSpendKey {
    pub policy_id: String,
    /// `Some(user_id)` when `policy.scope == BudgetScope::Each`, `None` when `Combined`.
    pub actor_user_id: Option<u64>,
    /// `Some(model_id)` when `policy.per == BudgetPer::Model`, `None` when `Set`.
    pub model_id: Option<String>,
}

/// Details of the strictest violated budget policy (mapped to HTTP `429 Policy budget exceeded`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetViolation {
    pub policy_id: String,
    pub audience_type: BudgetAudienceType,
    pub monthly_limit_micros: i64,
    pub spent_micros: i64,
    pub remaining_micros: i64,
    pub resets_at: String,
    pub resets_at_ms: i64,
}

/// Combined outcome of evaluating all workspace budget policies for a request.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetEvaluation {
    pub allowed: bool,
    pub violation: Option<BudgetViolation>,
    pub summaries: Vec<BudgetUsageSummary>,
}

/// Checks whether a budget policy is enabled, belongs to the actor's workspace, and targets `actor`.
pub fn policy_matches_actor(policy: &BudgetPolicy, actor: &BudgetActorContext) -> bool {
    if !policy.enabled || policy.workspace_id != actor.workspace_id {
        return false;
    }
    let user_id_str = actor.user_id.to_string();
    match policy.audience_type {
        BudgetAudienceType::Workspace => true,
        BudgetAudienceType::AllMembers => !actor.is_service_account,
        BudgetAudienceType::Tagged => {
            !actor.is_service_account
                && policy.audience_targets.iter().any(|target| {
                    actor
                        .member_tags
                        .iter()
                        .any(|tag| tag.eq_ignore_ascii_case(target))
                })
        }
        BudgetAudienceType::Members => {
            !actor.is_service_account
                && policy
                    .audience_targets
                    .iter()
                    .any(|target| target == &user_id_str)
        }
        BudgetAudienceType::AllServiceAccounts => actor.is_service_account,
        BudgetAudienceType::ServiceAccounts => {
            actor.is_service_account
                && policy
                    .audience_targets
                    .iter()
                    .any(|target| target == &user_id_str)
        }
    }
}

/// Checks whether a budget policy covers the requested model, vendor, and input price tier.
pub fn policy_matches_model(
    policy: &BudgetPolicy,
    model_id: &str,
    vendor: &str,
    input_price_per_million_micros: i64,
) -> bool {
    match policy.coverage {
        BudgetCoverage::All => true,
        BudgetCoverage::Models => {
            if policy
                .models
                .iter()
                .any(|m| m.eq_ignore_ascii_case(model_id))
            {
                return true;
            }
            let has_vendor_or_floor =
                !policy.vendors.is_empty() || policy.input_price_floor_micros.is_some();
            if !has_vendor_or_floor {
                return false;
            }
            let vendor_ok = policy.vendors.is_empty()
                || policy.vendors.iter().any(|v| v.eq_ignore_ascii_case(vendor));
            let floor_ok = policy
                .input_price_floor_micros
                .is_none_or(|floor| input_price_per_million_micros >= floor);
            vendor_ok && floor_ok
        }
    }
}

/// Evaluates all applicable workspace budget policies and returns both the strictest violation
/// (if any) and per-policy usage summaries.
pub fn evaluate_budgets<F>(
    policies: &[BudgetPolicy],
    actor: &BudgetActorContext,
    now_ms: i64,
    pending_cost_micros: i64,
    mut spend_lookup: F,
) -> BudgetEvaluation
where
    F: FnMut(&BudgetPolicy, &BudgetSpendKey) -> i64,
{
    let (_, resets_at_ms) = month_window_bounds_utc(now_ms);
    let resets_at = format_rfc3339_utc(resets_at_ms);
    let safe_pending = pending_cost_micros.max(0);

    let mut summaries = Vec::new();
    let mut strictest: Option<BudgetViolation> = None;

    for policy in policies {
        if !policy_matches_actor(policy, actor) {
            continue;
        }
        if !policy_matches_model(
            policy,
            &actor.model_id,
            &actor.vendor,
            actor.input_price_per_million_micros,
        ) {
            continue;
        }

        let key = BudgetSpendKey {
            policy_id: policy.policy_id.clone(),
            actor_user_id: match policy.scope {
                BudgetScope::Each => Some(actor.user_id),
                BudgetScope::Combined => None,
            },
            model_id: match policy.per {
                BudgetPer::Model => Some(actor.model_id.clone()),
                BudgetPer::Set => None,
            },
        };

        let spent_micros = spend_lookup(policy, &key).max(0);
        let limit_micros = policy.monthly_limit_micros.max(0);
        let percent = if limit_micros == 0 {
            100.0
        } else {
            ((spent_micros as f64 / limit_micros as f64) * 100.0).clamp(0.0, 100.0)
        };

        summaries.push(BudgetUsageSummary {
            policy_id: policy.policy_id.clone(),
            name: None,
            audience_type: policy.audience_type,
            monthly_limit_micros: limit_micros,
            spent_micros,
            percent,
            resets_at: resets_at.clone(),
        });

        let exceeded = spent_micros >= limit_micros
            || (safe_pending > 0 && spent_micros.saturating_add(safe_pending) > limit_micros);

        if exceeded {
            let remaining_micros = limit_micros.saturating_sub(spent_micros).max(0);
            let candidate = BudgetViolation {
                policy_id: policy.policy_id.clone(),
                audience_type: policy.audience_type,
                monthly_limit_micros: limit_micros,
                spent_micros,
                remaining_micros,
                resets_at: resets_at.clone(),
                resets_at_ms,
            };

            let replace = match &strictest {
                None => true,
                Some(current) => (
                    candidate.remaining_micros,
                    candidate.monthly_limit_micros,
                    candidate.policy_id.as_str(),
                ) < (
                    current.remaining_micros,
                    current.monthly_limit_micros,
                    current.policy_id.as_str(),
                ),
            };
            if replace {
                strictest = Some(candidate);
            }
        }
    }

    BudgetEvaluation {
        allowed: strictest.is_none(),
        violation: strictest,
        summaries,
    }
}
