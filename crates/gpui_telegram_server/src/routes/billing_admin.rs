use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use fabushi_subscription::catalog::MICROS_PER_USD;
use fabushi_subscription::fx::{cny_per_usd_fen_from_env, compute_gross_margin_bps};
use fabushi_subscription::routing::HostedRoutingPool;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::ApiKeyResourceScope;
use serde::Deserialize;
use serde_json::json;

use crate::routes::billing::{
    BillingCaller, broadcast_billing_update, compute_available_rails, enrich_billing_summary,
    resolve_billing_caller,
};
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::AppState;

const MAX_SINGLE_ADMIN_GRANT_USD_MICROS: i64 = 1_000_000 * MICROS_PER_USD;

/// Admin-only billing analytics, margin monitoring, credit grants, and redeem code generator routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/admin/billing/overview", get(admin_billing_overview))
        .route(
            "/api/v1/admin/billing/grant-credits",
            post(admin_grant_credits),
        )
        .route(
            "/api/v1/admin/billing/redeem-codes",
            post(admin_create_redeem_codes),
        )
        .route(
            "/api/v1/admin/billing/workspaces/{workspace_id}",
            get(admin_get_workspace),
        )
}

fn require_admin_caller(
    headers: &HeaderMap,
    state: &AppState,
) -> std::result::Result<BillingCaller, Response> {
    let caller = resolve_billing_caller(headers, state, ApiKeyResourceScope::Billing)?;
    if caller.scoped_key.is_some() {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "admin_session_required",
            "Admin billing endpoints require an authenticated support/admin user session",
        ));
    }
    if !caller.is_admin || !caller_is_admin(state, caller.user_id) {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin privileges required",
        ));
    }
    Ok(caller)
}

/// `GET /api/v1/admin/billing/overview` — platform-wide plan distribution, active subscriptions,
/// total prepaid liability, 30d recognized revenue vs upstream COGS & gross margin, live upstream
/// routing pool health, and payment rail readiness.
async fn admin_billing_overview(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    if let Err(resp) = require_admin_caller(&headers, &state) {
        return resp;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let fx_rate = cny_per_usd_fen_from_env();
    let stats = match state.db.billing_admin_overview_stats(now_ms, fx_rate) {
        Ok(s) => s,
        Err(e) => return map_telegram_err(e),
    };
    let gross_margin_bps = compute_gross_margin_bps(
        stats.recognized_revenue_30d_micros,
        stats.upstream_cost_30d_micros,
    );

    let pool = HostedRoutingPool::from_env();
    let health_snapshots = state.hosted_upstream_health.status_snapshot(now_ms);
    let targets: Vec<_> = pool
        .targets()
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "kind": t.kind.as_str(),
                "base_url": t.base_url,
                "key_count": t.api_keys.len(),
                "priority": t.priority,
                "weight": t.weight,
                "enabled": t.enabled,
                "supports_all_models": t.supports_all_models,
                "upstream_cost_multiplier_bps": t.upstream_cost_multiplier_bps,
                "healthy": state.hosted_upstream_health.is_healthy(&t.id, now_ms),
            })
        })
        .collect();
    let hosted_models_count = pool
        .hosted_model_descriptors(None)
        .into_iter()
        .filter(|m| m.available)
        .count();

    (
        StatusCode::OK,
        Json(json!({
            "generated_at_ms": now_ms,
            "cny_per_usd_fen": fx_rate,
            "total_workspaces": stats.total_workspaces,
            "workspaces_by_plan": stats.workspaces_by_plan,
            "active_subscriptions": stats.active_subscriptions,
            "grace_retry_subscriptions": stats.grace_retry_subscriptions,
            "total_credit_balance_micros": stats.total_credit_balance_micros,
            "open_reservations": stats.open_reservations,
            "revenue_30d": {
                "paid_subscription_invoices_usd_micros": stats.paid_subscription_invoices_30d_usd_micros,
                "paid_topup_invoices_usd_micros": stats.paid_topup_invoices_30d_usd_micros,
                "billed_usage_micros": stats.billed_usage_30d_micros,
                "list_usage_micros": stats.list_usage_30d_micros,
                "recognized_revenue_micros": stats.recognized_revenue_30d_micros,
                "upstream_cost_micros": stats.upstream_cost_30d_micros,
                "gross_margin_micros": stats.gross_margin_30d_micros,
                "gross_margin_bps": gross_margin_bps,
                "usage_events_by_caller_kind": stats.usage_events_30d_by_caller_kind,
            },
            "hosted_gateway": {
                "ready": pool.is_ready(),
                "available_models_count": hosted_models_count,
                "targets": targets,
                "health": health_snapshots,
            },
            "available_rails": compute_available_rails(),
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct AdminGrantCreditsBody {
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    user_id: Option<u64>,
    amount_usd_micros: i64,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// `POST /api/v1/admin/billing/grant-credits` — idempotent manual credit grant with audit ledger entry.
async fn admin_grant_credits(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<AdminGrantCreditsBody>,
) -> Response {
    let admin = match require_admin_caller(&headers, &state) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if body.amount_usd_micros <= 0 || body.amount_usd_micros > MAX_SINGLE_ADMIN_GRANT_USD_MICROS {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_amount",
            "amount_usd_micros must be positive and within safety bounds",
        );
    }

    let (workspace_id, owner_uid) = match (
        body.workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        body.user_id,
    ) {
        (Some(ws_id), opt_uid) => match state.db.billing_get_workspace(ws_id) {
            Ok(Some(ws)) => (ws.workspace_id, ws.owner_user_id),
            Ok(None) => match opt_uid {
                Some(uid) => match state
                    .db
                    .billing_ensure_personal_workspace(UserId(uid), &format!("user_{uid}"))
                {
                    Ok(ws) => (ws.workspace_id, ws.owner_user_id),
                    Err(e) => return map_telegram_err(e),
                },
                None => {
                    return err_resp(
                        StatusCode::NOT_FOUND,
                        "workspace_not_found",
                        "Target billing workspace not found",
                    );
                }
            },
            Err(e) => return map_telegram_err(e),
        },
        (None, Some(uid)) => match state
            .db
            .billing_ensure_personal_workspace(UserId(uid), &format!("user_{uid}"))
        {
            Ok(ws) => (ws.workspace_id, ws.owner_user_id),
            Err(e) => return map_telegram_err(e),
        },
        (None, None) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_target",
                "Either workspace_id or user_id is required",
            );
        }
    };

    let desc = body
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("Admin grant by user_{}: {s}", admin.user_id.0))
        .unwrap_or_else(|| format!("Admin credit grant by user_{}", admin.user_id.0));
    let ref_id = format!("admin:{}", admin.user_id.0);

    match state.db.billing_credit_workspace(
        &workspace_id,
        owner_uid,
        "admin_grant",
        body.amount_usd_micros,
        0,
        body.idempotency_key.as_deref(),
        Some(&ref_id),
        &desc,
    ) {
        Ok(entry) => {
            broadcast_billing_update(
                &state,
                &workspace_id,
                "admin_grant",
                Some(&entry.entry_id),
                None,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "workspace_id": workspace_id,
                    "new_balance_micros": entry.balance_after_micros,
                    "ledger_entry": entry,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
struct AdminCreateRedeemCodesBody {
    count: usize,
    plan_type: String,
    #[serde(default)]
    days: Option<u32>,
    #[serde(default)]
    prefix: Option<String>,
}

/// `POST /api/v1/admin/billing/redeem-codes` — batch-generates promotional Go pass or USD credit codes.
async fn admin_create_redeem_codes(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<AdminCreateRedeemCodesBody>,
) -> Response {
    if let Err(resp) = require_admin_caller(&headers, &state) {
        return resp;
    }
    let days = body.days.unwrap_or(30);
    let prefix = body.prefix.as_deref().unwrap_or("FABUSHI");
    match state
        .db
        .billing_admin_batch_create_redeem_codes(body.count, &body.plan_type, days, prefix)
    {
        Ok(codes) => (
            StatusCode::CREATED,
            Json(json!({
                "ok": true,
                "count": codes.len(),
                "plan_type": body.plan_type.trim().to_ascii_lowercase(),
                "days": days,
                "codes": codes,
            })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

/// `GET /api/v1/admin/billing/workspaces/{workspace_id}` — inspects full billing summary,
/// invoices, and immutable credit ledger for any workspace.
async fn admin_get_workspace(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(workspace_id): Path<String>,
) -> Response {
    if let Err(resp) = require_admin_caller(&headers, &state) {
        return resp;
    }
    let trimmed = workspace_id.trim();
    let ws = match state.db.billing_get_workspace(trimmed) {
        Ok(Some(w)) => w,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "workspace_not_found",
                "Billing workspace not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut summary = match state
        .db
        .billing_get_summary(&ws.workspace_id, ws.owner_user_id, now_ms)
    {
        Ok(s) => s,
        Err(e) => return map_telegram_err(e),
    };
    enrich_billing_summary(&mut summary);
    let credit_ledger = match state.db.billing_list_credit_ledger(&ws.workspace_id, 50) {
        Ok(entries) => entries,
        Err(e) => return map_telegram_err(e),
    };

    (
        StatusCode::OK,
        Json(json!({
            "workspace_id": ws.workspace_id,
            "owner_user_id": ws.owner_user_id.0,
            "summary": summary,
            "credit_ledger": credit_ledger,
        })),
    )
        .into_response()
}
