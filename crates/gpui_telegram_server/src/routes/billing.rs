use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, patch, post, put},
};
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::api_keys::{
    API_KEY_PREFIX, check_api_key_access, is_valid_api_key_format,
};
use fabushi_subscription::catalog::{
    MICROS_PER_USD, ModelCostOverride, model_catalog, plan_catalog, plan_entry,
};
use fabushi_subscription::csv_export::format_usage_csv;
use fabushi_subscription::fx::{CheckoutQuote, cny_per_usd_fen_from_env};
use fabushi_subscription::payments::wechat::WECHAT_API_V3_KEY_LEN;
use fabushi_subscription::routing::HostedRoutingPool;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, AutoRechargeRule,
    BillingPaymentRail, BillingPlanId, BudgetAudienceType, BudgetCoverage, BudgetPer, BudgetScope,
    CheckoutRequest, CheckoutResponse, OrderStatusResponse, PaymentRailAvailability,
    RedeemCodeRequest, ScopedApiKey,
};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session_store::TokenVerifyOutcome;
use crate::db::billing_store::{
    CreateApiKeyInput, CreateBudgetPolicyInput, UpdateBudgetPolicyInput, UpsertByokProviderInput,
    parse_subscription_entry_kind,
};
use crate::routes::billing_cn::{
    alipay_billing_webhook, create_alipay_checkout, create_wechat_checkout, iap_verify,
    wechat_billing_webhook,
};
use crate::routes::billing_stripe::{billing_portal, create_stripe_checkout, stripe_webhook};
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, sync_mem_user_to_db};

/// Authenticated billing & metered gateway caller context resolved from either a session
/// `AuthBearer` token or a scoped `fb_sk_*` personal/service-account API key.
#[derive(Debug, Clone)]
pub struct BillingCaller {
    pub user_id: UserId,
    pub workspace_id: String,
    pub is_service_account: bool,
    pub is_admin: bool,
    pub api_key_id: Option<String>,
    pub scoped_key: Option<ScopedApiKey>,
}

pub(crate) fn env_non_empty(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn env_bool(var: &str) -> bool {
    env_non_empty(var).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Broadcasts a lightweight protocol-compatible WebSocket billing update notification to all active
/// members (including owner) of `workspace_id` using `UpdateEvent::BotActivityChanged` with
/// `chat_id = ChatId(0)` and `state = "billing_updated:<reason>"`.
pub(crate) fn broadcast_billing_update(
    state: &AppState,
    workspace_id: &str,
    reason: &str,
    order_id: Option<&str>,
    invoice_id: Option<&str>,
) {
    let recipients = state
        .db
        .billing_workspace_member_user_ids(workspace_id)
        .unwrap_or_default();
    if recipients.is_empty() {
        return;
    }
    let ws_opt = state.db.billing_get_workspace(workspace_id).ok().flatten();
    let plan_tier = ws_opt
        .as_ref()
        .map(|w| w.plan_tier.as_str())
        .unwrap_or("free");
    let credit_balance_micros = ws_opt
        .as_ref()
        .map(|w| w.credit_balance_micros)
        .unwrap_or(0);
    let detail_json = json!({
        "workspace_id": workspace_id,
        "reason": reason,
        "plan_tier": plan_tier,
        "credit_balance_micros": credit_balance_micros,
        "order_id": order_id,
        "invoice_id": invoice_id,
        "timestamp_ms": chrono::Utc::now().timestamp_millis(),
    })
    .to_string();
    let state_tag = format!("billing_updated:{reason}");
    for uid in recipients {
        let ev = gpui_telegram_proto::sync::UpdateEvent::BotActivityChanged {
            chat_id: gpui_telegram_core::types::ChatId(0),
            bot_user_id: uid,
            state: state_tag.clone(),
            detail: Some(detail_json.clone()),
        };
        state
            .gateway_hub
            .broadcast_to_user(uid, gpui_telegram_proto::ws::WsServerFrame::Update(ev));
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn extract_raw_auth_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth_hdr) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let stripped = auth_hdr
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(tok) = stripped {
            return Some(tok.to_string());
        }
    }
    if let Some(key_hdr) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let trimmed = key_hdr.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_requested_workspace(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-opencode-org-id")
        .or_else(|| headers.get("x-org-id"))
        .or_else(|| headers.get("x-workspace-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolves an authenticated caller from `Authorization: Bearer ...` or `x-api-key: ...`.
///
/// Supports BOTH standard user session tokens (full member access) and scoped `fb_sk_*`
/// workspace API keys (`401` on invalid/revoked/expired key, `403` on missing scope).
pub(crate) fn resolve_billing_caller(
    headers: &HeaderMap,
    state: &AppState,
    required_scope: ApiKeyResourceScope,
) -> Result<BillingCaller, Response> {
    let token = extract_raw_auth_token(headers).ok_or_else(|| {
        err_resp(
            StatusCode::UNAUTHORIZED,
            "missing_token",
            "Authorization Bearer token or x-api-key header is required",
        )
    })?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let requested_ws = extract_requested_workspace(headers);

    if token.starts_with(API_KEY_PREFIX) {
        if !is_valid_api_key_format(&token) {
            return Err(err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_api_key",
                "Malformed fb_sk_ API key",
            ));
        }
        let key = state
            .db
            .billing_lookup_api_key_by_raw(&token)
            .map_err(map_telegram_err)?
            .ok_or_else(|| {
                err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_api_key",
                    "API key is invalid or unknown",
                )
            })?;

        if let Err(err) = check_api_key_access(&key, required_scope, now_ms) {
            return Err(match err {
                SubscriptionError::ApiKeyRevoked => err_resp(
                    StatusCode::UNAUTHORIZED,
                    "api_key_revoked",
                    "API key has been revoked",
                ),
                SubscriptionError::ApiKeyExpired { .. } => err_resp(
                    StatusCode::UNAUTHORIZED,
                    "api_key_expired",
                    "API key has expired",
                ),
                SubscriptionError::InsufficientScope { required } => err_resp(
                    StatusCode::FORBIDDEN,
                    "insufficient_scope",
                    &format!("API key lacks required scope `{required}`"),
                ),
                other => err_resp(StatusCode::UNAUTHORIZED, "unauthorized", &other.to_string()),
            });
        }

        if let Some(req_ws) = requested_ws
            && req_ws != key.workspace_id
        {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "workspace_mismatch",
                "API key is not authorized for the requested workspace",
            ));
        }

        let _ = state
            .db
            .billing_touch_api_key_last_used(&key.key_id, now_ms);
        return Ok(BillingCaller {
            user_id: UserId(key.owner_user_id),
            workspace_id: key.workspace_id.clone(),
            is_service_account: key.account_kind == ApiKeyAccountKind::ServiceAccount,
            is_admin: false,
            api_key_id: Some(key.key_id.clone()),
            scoped_key: Some(key),
        });
    }

    let user_id = match state.session_store.verify_token_with_status(&token) {
        Ok(TokenVerifyOutcome::Valid(rec)) => UserId(rec.user_id),
        Ok(TokenVerifyOutcome::NotFound) => state
            .session_manager
            .verify_token(&token)
            .map(|s| s.user_id)
            .ok_or_else(|| {
                err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_token",
                    "Session token is invalid, expired, or revoked",
                )
            })?,
        Ok(TokenVerifyOutcome::Rejected) | Err(_) => {
            return Err(err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "Session token is invalid, expired, or revoked",
            ));
        }
    };

    if let Ok(None) = state.db.get_user(user_id) {
        let _ = sync_mem_user_to_db(state, user_id);
    }
    let display_name = state
        .db
        .get_user(user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username.or(Some(u.first_name)))
        .unwrap_or_else(|| format!("user_{}", user_id.0));
    let personal_ws = state
        .db
        .billing_ensure_personal_workspace(user_id, &display_name)
        .map_err(map_telegram_err)?;

    let is_admin = caller_is_admin(state, user_id);
    let workspace_id = match requested_ws {
        Some(req_ws) if req_ws != personal_ws.workspace_id => {
            let is_member = state
                .db
                .billing_is_workspace_member(&req_ws, user_id)
                .map_err(map_telegram_err)?;
            if !is_member && !is_admin {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller is not an active member of the requested workspace",
                ));
            }
            req_ws
        }
        _ => personal_ws.workspace_id,
    };

    Ok(BillingCaller {
        user_id,
        workspace_id,
        is_service_account: false,
        is_admin,
        api_key_id: None,
        scoped_key: None,
    })
}

/// Builds the complete Fabushi AI Billing, Multi-Rail Payment, Budgets, Scoped API Keys,
/// BYOK Providers, Usage Limits/Export, and Actor JWKS router.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/billing/plans", get(get_plans))
        .route("/api/v1/billing/summary", get(get_summary))
        .route("/api/v1/billing/orders/{order_id}", get(get_order_status))
        .route(
            "/api/v1/billing/checkout/subscription",
            post(checkout_subscription),
        )
        .route("/api/v1/billing/checkout/credits", post(checkout_credits))
        .route("/api/v1/billing/portal", post(billing_portal))
        .route("/api/v1/billing/webhooks/stripe", post(stripe_webhook))
        .route(
            "/api/v1/billing/webhooks/alipay",
            post(alipay_billing_webhook),
        )
        .route(
            "/api/v1/billing/webhooks/wechat",
            post(wechat_billing_webhook),
        )
        .route("/api/v1/billing/iap/verify", post(iap_verify))
        .route(
            "/api/v1/billing/subscription/pay-with-credit",
            post(pay_subscription_with_credit),
        )
        .route(
            "/api/v1/billing/subscription/cancel",
            post(cancel_subscription),
        )
        .route("/api/v1/billing/extra-usage", post(set_extra_usage))
        .route("/api/v1/billing/auto-recharge", put(set_auto_recharge))
        .route("/api/v1/billing/redeem", post(redeem_code))
        .route("/api/v1/billing/usage/limits", get(get_usage_limits))
        .route("/api/experimental/usage/limits", get(get_usage_limits))
        .route("/api/v1/inference/go/v1/usage", get(get_go_usage))
        .route("/api/v1/billing/usage/export", get(export_usage))
        .route(
            "/api/v1/billing/budgets",
            get(list_budgets).post(create_budget),
        )
        .route(
            "/api/v1/billing/budgets/{id}",
            patch(patch_budget).delete(delete_budget),
        )
        .route(
            "/api/v1/billing/api-keys",
            get(list_api_keys).post(create_api_key),
        )
        .route("/api/v1/billing/api-keys/{id}", delete(revoke_api_key))
        .route(
            "/api/v1/billing/byok-providers",
            get(list_byok_providers).post(upsert_byok_provider),
        )
        .route(
            "/api/v1/billing/byok-providers/{slug}",
            delete(delete_byok_provider),
        )
        .route(
            "/api/v1/inference/.well-known/jwks.json",
            get(get_inference_jwks),
        )
}

/// Computes live server-side payment rail availability & capability descriptors from env config.
pub(crate) fn compute_available_rails() -> Vec<PaymentRailAvailability> {
    let stripe_key = env_non_empty("STRIPE_SECRET_KEY");
    let stripe_wh = env_non_empty("STRIPE_WEBHOOK_SECRET");
    let stripe_configured = stripe_key.is_some() && stripe_wh.is_some();
    let stripe_note = if stripe_configured {
        if stripe_key.as_deref().is_some_and(|k| k.starts_with("sk_live_")) {
            Some("Live mode (cards, Link; one-time Alipay/WeChat)".to_string())
        } else {
            Some("Test mode configured".to_string())
        }
    } else {
        Some("Set STRIPE_SECRET_KEY and STRIPE_WEBHOOK_SECRET".to_string())
    };

    let alipay_configured =
        env_non_empty("ALIPAY_PRIVATE_KEY").is_some() && env_non_empty("ALIPAY_PUBLIC_KEY").is_some();
    let alipay_note = if alipay_configured {
        Some("CNY direct RSA2 checkout & time passes".to_string())
    } else {
        Some("Set ALIPAY_PRIVATE_KEY and ALIPAY_PUBLIC_KEY".to_string())
    };

    let wechat_configured = env_non_empty("WECHAT_MCH_ID").is_some()
        && env_non_empty("WECHAT_PRIVATE_KEY").is_some()
        && env_non_empty("WECHAT_API_V3_KEY").is_some_and(|k| k.len() == WECHAT_API_V3_KEY_LEN)
        && env_non_empty("WECHAT_PLATFORM_PUBLIC_KEY").is_some();
    let wechat_live = env_non_empty("WECHAT_API_BASE").is_some() || env_bool("WECHAT_USE_LIVE_API");
    let wechat_note = if wechat_configured {
        if wechat_live {
            Some("CNY Native QR live API enabled".to_string())
        } else {
            Some("CNY Native QR configured (test/offline QR mode)".to_string())
        }
    } else {
        Some("Set WECHAT_MCH_ID, WECHAT_PRIVATE_KEY, WECHAT_API_V3_KEY, WECHAT_PLATFORM_PUBLIC_KEY".to_string())
    };

    let apple_iap_configured = env_non_empty("APPLE_IAP_PUBLIC_KEY").is_some();
    let google_play_configured = env_non_empty("GOOGLE_PLAY_PUBLIC_KEY").is_some();

    vec![
        PaymentRailAvailability {
            rail: BillingPaymentRail::Stripe,
            configured: stripe_configured,
            supports_subscription: true,
            supports_credits: true,
            supports_time_pass: true,
            default_currency: "USD".to_string(),
            note: stripe_note,
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::Alipay,
            configured: alipay_configured,
            supports_subscription: false,
            supports_credits: true,
            supports_time_pass: true,
            default_currency: "CNY".to_string(),
            note: alipay_note,
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::Wechat,
            configured: wechat_configured,
            supports_subscription: false,
            supports_credits: true,
            supports_time_pass: true,
            default_currency: "CNY".to_string(),
            note: wechat_note,
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::Credit,
            configured: true,
            supports_subscription: true,
            supports_credits: false,
            supports_time_pass: true,
            default_currency: "USD".to_string(),
            note: Some("Pay subscriptions or 30/90/365d passes from USD credit balance".to_string()),
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::Redeem,
            configured: true,
            supports_subscription: false,
            supports_credits: true,
            supports_time_pass: true,
            default_currency: "USD".to_string(),
            note: Some("Redeem gift or promo codes for Go passes or USD credits".to_string()),
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::AppleIap,
            configured: apple_iap_configured,
            supports_subscription: true,
            supports_credits: true,
            supports_time_pass: false,
            default_currency: "USD".to_string(),
            note: if apple_iap_configured {
                Some("Apple StoreKit 2 JWS verification enabled".to_string())
            } else {
                Some("Set APPLE_IAP_PUBLIC_KEY".to_string())
            },
        },
        PaymentRailAvailability {
            rail: BillingPaymentRail::GooglePlay,
            configured: google_play_configured,
            supports_subscription: true,
            supports_credits: true,
            supports_time_pass: false,
            default_currency: "USD".to_string(),
            note: if google_play_configured {
                Some("Google Play RSA-SHA256 verification enabled".to_string())
            } else {
                Some("Set GOOGLE_PLAY_PUBLIC_KEY".to_string())
            },
        },
    ]
}

async fn get_plans() -> Response {
    let plans = plan_catalog();
    let models: Vec<_> = model_catalog()
        .into_iter()
        .map(|m| {
            json!({
                "model_id": m.model_id,
                "vendor": m.vendor,
                "display_name": m.display_name,
                "tier": m.tier_label(),
                "is_free": m.is_free,
                "included_in_go": m.included_in_go,
                "context_window": m.context_window,
                "go_monthly_cap_micros": m.go_monthly_cap_micros,
                "go_plus_monthly_cap_micros": m.go_plus_monthly_cap_micros,
                "go_team_monthly_cap_micros": m.go_team_monthly_cap_micros,
                "input_per_million_micros": m.input_per_million_micros,
                "output_per_million_micros": m.output_per_million_micros,
                "reasoning_per_million_micros": m.reasoning_per_million_micros,
                "cache_read_per_million_micros": m.cache_read_per_million_micros,
                "cache_write_5m_per_million_micros": m.cache_write_5m_per_million_micros,
                "cache_write_1h_per_million_micros": m.cache_write_1h_per_million_micros,
            })
        })
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "plans": plans,
            "models": models,
            "cny_per_usd_fen": cny_per_usd_fen_from_env(),
            "available_rails": compute_available_rails(),
        })),
    )
        .into_response()
}

pub(crate) fn enrich_billing_summary(summary: &mut gpui_telegram_proto::BillingSummary) {
    let pool = HostedRoutingPool::from_env();
    let hosted_models_count = pool
        .hosted_model_descriptors(None)
        .into_iter()
        .filter(|m| m.available)
        .count();
    summary.available_rails = compute_available_rails();
    summary.cny_per_usd_fen = cny_per_usd_fen_from_env();
    summary.hosted_gateway_ready = pool.is_ready();
    summary.hosted_models_count = u32::try_from(hosted_models_count).unwrap_or(u32::MAX);
}

async fn get_summary(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state
        .db
        .billing_get_summary(&caller.workspace_id, caller.user_id, now_ms)
    {
        Ok(mut summary) => {
            enrich_billing_summary(&mut summary);
            (StatusCode::OK, Json(summary)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

/// `GET /api/v1/billing/orders/{order_id}` — returns pollable payment & fulfillment status scoped
/// strictly to the authenticated caller's workspace (or admin).
async fn get_order_status(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let trimmed = order_id.trim();
    if trimmed.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_order_id",
            "order_id cannot be empty",
        );
    }
    let mut invoice = match state.db.billing_get_invoice_by_order_id(trimmed) {
        Ok(Some(inv)) if inv.workspace_id == caller.workspace_id || caller.is_admin => inv,
        Ok(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "Billing order not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    if invoice.status == "open" && invoice.due_at_ms.is_some_and(|exp| exp <= now_ms) {
        if invoice.order_id.is_some()
            && let Ok(false) = state
                .db
                .billing_mark_invoice_expired(&invoice.invoice_id, now_ms)
            && let Ok(Some(fresh)) = state.db.billing_get_invoice_by_order_id(trimmed)
        {
            invoice = fresh;
        }
        if invoice.status == "open" && invoice.due_at_ms.is_some_and(|exp| exp <= now_ms) {
            invoice.status = "expired".to_string();
        }
    }
    let plan_id = parse_subscription_entry_kind(&invoice.entry_kind).map(|(p, _, _)| p);
    let resp = OrderStatusResponse {
        order_id: invoice
            .order_id
            .clone()
            .unwrap_or_else(|| invoice.invoice_id.clone()),
        invoice_id: invoice.invoice_id,
        status: invoice.status,
        rail: invoice.rail,
        currency: invoice.currency,
        total_micros: invoice.total_micros,
        credited_usd_micros: invoice.credited_usd_micros,
        plan_id,
        paid_at_ms: invoice.paid_at_ms,
        expires_at_ms: invoice.due_at_ms,
    };
    (StatusCode::OK, Json(resp)).into_response()
}

async fn checkout_subscription(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CheckoutRequest>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let plan_id = match req.plan_id {
        Some(p) if p.is_go_plan() => p,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_plan",
                "Subscription checkout requires plan_id of `go`, `go_plus`, or `go_team`",
            );
        }
    };
    let entry = plan_entry(plan_id);
    let seats = req.seat_count.unwrap_or(entry.min_seats);
    let cny_per_usd_fen = cny_per_usd_fen_from_env();
    let quote = match CheckoutQuote::for_subscription(
        plan_id,
        seats,
        req.duration_days,
        req.rail,
        req.currency.as_deref(),
        cny_per_usd_fen,
    ) {
        Ok(q) => q,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_checkout", &e.to_string()),
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let base_url = state.config.normalized_public_base_url();
    if req.rail == BillingPaymentRail::Credit {
        if let Some(days) = req.duration_days {
            return match state.db.billing_purchase_duration_pass_with_credit(
                &caller.workspace_id,
                caller.user_id,
                plan_id,
                seats,
                days,
                quote.total_micros,
                now_ms,
            ) {
                Ok((sub, invoice_id, _new_bal)) => {
                    broadcast_billing_update(
                        &state,
                        &caller.workspace_id,
                        "credit_time_pass",
                        Some(&sub.sub_id),
                        Some(&invoice_id),
                    );
                    (
                        StatusCode::OK,
                        Json(CheckoutResponse {
                            checkout_id: sub.sub_id.clone(),
                            order_id: sub.sub_id,
                            rail: BillingPaymentRail::Credit,
                            status: "paid".to_string(),
                            currency: quote.currency,
                            subtotal_micros: quote.subtotal_micros,
                            fee_micros: 0,
                            total_micros: quote.total_micros,
                            checkout_url: None,
                            client_secret: None,
                            qr_code_url: None,
                            order_string: None,
                            expires_at_ms: None,
                            invoice_id: Some(invoice_id.clone()),
                            credited_usd_micros: None,
                            cny_per_usd_fen: None,
                            poll_url: Some(format!("{base_url}/api/v1/billing/orders/{invoice_id}")),
                        }),
                    )
                        .into_response()
                }
                Err(e) => map_pay_with_credit_err(e),
            };
        }

        return match state.db.billing_pay_subscription_with_credit(
            &caller.workspace_id,
            caller.user_id,
            plan_id,
            seats,
            now_ms,
        ) {
            Ok((sub, _new_bal)) => {
                broadcast_billing_update(
                    &state,
                    &caller.workspace_id,
                    "pay_with_credit",
                    Some(&sub.sub_id),
                    None,
                );
                (
                    StatusCode::OK,
                    Json(CheckoutResponse {
                        checkout_id: sub.sub_id.clone(),
                        order_id: sub.sub_id,
                        rail: BillingPaymentRail::Credit,
                        status: "paid".to_string(),
                        currency: quote.currency,
                        subtotal_micros: quote.subtotal_micros,
                        fee_micros: 0,
                        total_micros: quote.total_micros,
                        checkout_url: None,
                        client_secret: None,
                        qr_code_url: None,
                        order_string: None,
                        expires_at_ms: None,
                        invoice_id: None,
                        credited_usd_micros: None,
                        cny_per_usd_fen: None,
                        poll_url: None,
                    }),
                )
                    .into_response()
            }
            Err(e) => map_pay_with_credit_err(e),
        };
    }

    let entry_kind = match req.duration_days {
        Some(days) => format!("subscription:{}:{seats}:{days}d", plan_id.as_str()),
        None => format!("subscription:{}:{seats}", plan_id.as_str()),
    };
    match req.rail {
        BillingPaymentRail::Stripe => {
            // Explicit `duration_days` buys a one-time time pass (`mode=payment`, enabling
            // Alipay/WeChat Pay via Stripe); omitting it starts a recurring monthly subscription
            // (`mode=subscription`, strictly card & Link only).
            let is_recurring_subscription = req.duration_days.is_none();
            create_stripe_checkout(
                &state,
                &caller,
                &req,
                entry_kind,
                &quote,
                is_recurring_subscription,
            )
            .await
        }
        BillingPaymentRail::Alipay => {
            create_alipay_checkout(&state, &caller, &req, entry_kind, &quote).await
        }
        BillingPaymentRail::Wechat => {
            create_wechat_checkout(&state, &caller, &req, entry_kind, &quote).await
        }
        other => err_resp(
            StatusCode::BAD_REQUEST,
            "unsupported_rail",
            &format!("Rail `{other}` is not supported on subscription checkout"),
        ),
    }
}

async fn checkout_credits(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CheckoutRequest>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let amount_micros = match req.amount_usd_micros {
        Some(v) if v >= MICROS_PER_USD => v,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_amount",
                "Credit top-up requires amount_usd_micros >= 1000000 ($1.00)",
            );
        }
    };
    let cny_per_usd_fen = cny_per_usd_fen_from_env();
    let quote = match CheckoutQuote::for_credits(
        amount_micros,
        req.rail,
        req.currency.as_deref(),
        cny_per_usd_fen,
    ) {
        Ok(q) => q,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_checkout", &e.to_string()),
    };

    let entry_kind = "Balance top-up".to_string();
    match req.rail {
        BillingPaymentRail::Stripe => {
            create_stripe_checkout(&state, &caller, &req, entry_kind, &quote, false).await
        }
        BillingPaymentRail::Alipay => {
            create_alipay_checkout(&state, &caller, &req, entry_kind, &quote).await
        }
        BillingPaymentRail::Wechat => {
            create_wechat_checkout(&state, &caller, &req, entry_kind, &quote).await
        }
        other => err_resp(
            StatusCode::BAD_REQUEST,
            "unsupported_rail",
            &format!("Rail `{other}` is not supported for credit top-ups"),
        ),
    }
}

fn map_pay_with_credit_err(err: gpui_telegram_core::error::TelegramError) -> Response {
    let msg = err.to_string();
    if msg.contains("insufficient_funds") {
        return err_resp(
            StatusCode::PAYMENT_REQUIRED,
            "insufficient_funds",
            "Insufficient account funds",
        );
    }
    map_telegram_err(err)
}

#[derive(Debug, Deserialize)]
struct PayWithCreditBody {
    plan_id: BillingPlanId,
    #[serde(default)]
    seat_count: Option<u32>,
}

async fn pay_subscription_with_credit(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<PayWithCreditBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let min_seats = plan_entry(body.plan_id).min_seats;
    let seats = body.seat_count.unwrap_or(min_seats);
    let now_ms = chrono::Utc::now().timestamp_millis();

    match state.db.billing_pay_subscription_with_credit(
        &caller.workspace_id,
        caller.user_id,
        body.plan_id,
        seats,
        now_ms,
    ) {
        Ok((subscription, credit_balance_micros)) => {
            broadcast_billing_update(
                &state,
                &caller.workspace_id,
                "pay_with_credit",
                Some(&subscription.sub_id),
                None,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "subscription": subscription,
                    "credit_balance_micros": credit_balance_micros,
                })),
            )
                .into_response()
        }
        Err(e) => map_pay_with_credit_err(e),
    }
}

#[derive(Debug, Default, Deserialize)]
struct CancelSubBody {
    #[serde(default)]
    immediate: bool,
}

async fn cancel_subscription(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Option<Json<CancelSubBody>>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let immediate = body.map(|Json(b)| b.immediate).unwrap_or(false);
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state
        .db
        .billing_cancel_subscription(&caller.workspace_id, immediate, now_ms)
    {
        Ok(Some(sub)) => {
            broadcast_billing_update(
                &state,
                &caller.workspace_id,
                "subscription_canceled",
                Some(&sub.sub_id),
                None,
            );
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "subscription": sub })),
            )
                .into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "subscription_not_found",
            "No active subscription found for this workspace",
        ),
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
struct ExtraUsageBody {
    enabled: bool,
}

async fn set_extra_usage(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<ExtraUsageBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state.db.billing_set_extra_usage(&caller.workspace_id, body.enabled)
    {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "workspace_id": caller.workspace_id, "extra_usage_enabled": body.enabled, })),
        ).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn set_auto_recharge(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(mut rule): Json<AutoRechargeRule>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if rule.trigger_usd_micros < 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auto_recharge",
            "trigger_usd_micros must be non-negative",
        );
    }
    if rule.enabled && rule.topup_usd_micros < MICROS_PER_USD {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auto_recharge",
            "topup_usd_micros must be at least 1000000 ($1.00) when auto-recharge is enabled",
        );
    }
    if rule.enabled {
        rule.disabled_reason = None;
    }
    match state
        .db
        .billing_set_auto_recharge(&caller.workspace_id, &rule)
    {
        Ok(_) => (
            StatusCode::OK,
            Json(
                json!({ "ok": true, "workspace_id": caller.workspace_id, "auto_recharge": rule, }),
            ),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn redeem_code(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RedeemCodeRequest>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let username = state
        .db
        .get_user(caller.user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", caller.user_id.0));

    match state
        .db
        .billing_redeem_code_atomic(caller.user_id, &username, &req.code)
    {
        Ok(resp) => {
            let ws_id = crate::db::billing_store::personal_workspace_id(caller.user_id);
            broadcast_billing_update(&state, &ws_id, "redeem_code", Some(&resp.code), None);
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn get_usage_limits(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::UsageRead) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let base_url = state.config.normalized_public_base_url();
    match state.db.billing_get_usage_limits(
        &caller.workspace_id,
        caller.user_id,
        caller.is_service_account,
        &base_url,
        now_ms,
    ) {
        Ok(limits) => (StatusCode::OK, Json(limits)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn get_go_usage(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::UsageRead) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let base_url = state.config.normalized_public_base_url();
    match state.db.billing_get_usage_limits(
        &caller.workspace_id,
        caller.user_id,
        caller.is_service_account,
        &base_url,
        now_ms,
    ) {
        Ok(limits) => match limits.go {
            Some(go) => (StatusCode::OK, Json(json!({ "usage": go }))).into_response(),
            None => err_resp(
                StatusCode::FORBIDDEN,
                "EntitlementError",
                "Active Fabushi Go subscription required",
            ),
        },
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Default, Deserialize)]
struct UsageExportQuery {
    #[serde(default)]
    days: Option<u32>,
    #[serde(default)]
    format: Option<String>,
}

async fn export_usage(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Query(query): Query<UsageExportQuery>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::UsageRead) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let days = query.days.unwrap_or(30).clamp(1, 365);
    let format = query
        .format
        .as_deref()
        .unwrap_or("csv")
        .trim()
        .to_ascii_lowercase();
    let now_ms = chrono::Utc::now().timestamp_millis();

    let rows = match state
        .db
        .billing_export_usage_events(&caller.workspace_id, days, now_ms)
    {
        Ok(r) => r,
        Err(e) => return map_telegram_err(e),
    };

    match format.as_str() {
        "json" => (
            StatusCode::OK,
            Json(json!({ "workspace_id": caller.workspace_id, "days": days, "rows": rows, })),
        )
            .into_response(),
        "csv" => {
            let csv = format_usage_csv(&rows);
            let mut resp = (StatusCode::OK, csv).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            );
            resp.headers_mut().insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"fabushi-usage.csv\""),
            );
            resp
        }
        other => err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_format",
            &format!("Unsupported export format `{other}`; expected `csv` or `json`"),
        ),
    }
}

async fn get_inference_jwks(State(state): State<Arc<AppState>>) -> Response {
    let jwks = state.billing_actor_signer.jwks();
    let mut resp = (StatusCode::OK, Json(jwks)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp
}

#[derive(Debug, Deserialize)]
struct CreateBudgetBody {
    #[serde(default)]
    name: Option<String>,
    audience_type: BudgetAudienceType,
    #[serde(default)]
    audience_targets: Vec<String>,
    #[serde(default = "default_budget_scope")]
    scope: BudgetScope,
    #[serde(default = "default_budget_per")]
    per: BudgetPer,
    #[serde(default = "default_budget_coverage")]
    coverage: BudgetCoverage,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    vendors: Vec<String>,
    #[serde(default)]
    input_price_floor_micros: Option<i64>,
    monthly_limit_micros: i64,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_budget_scope() -> BudgetScope {
    BudgetScope::Combined
}

fn default_budget_per() -> BudgetPer {
    BudgetPer::Set
}

fn default_budget_coverage() -> BudgetCoverage {
    BudgetCoverage::All
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
struct PatchBudgetBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    audience_type: Option<BudgetAudienceType>,
    #[serde(default)]
    audience_targets: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<BudgetScope>,
    #[serde(default)]
    per: Option<BudgetPer>,
    #[serde(default)]
    coverage: Option<BudgetCoverage>,
    #[serde(default)]
    models: Option<Vec<String>>,
    #[serde(default)]
    vendors: Option<Vec<String>>,
    #[serde(default)]
    input_price_floor_micros: Option<i64>,
    #[serde(default)]
    monthly_limit_micros: Option<i64>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn list_budgets(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Budgets) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state.db.billing_list_budget_policies(&caller.workspace_id) {
        Ok(budgets) => (
            StatusCode::OK,
            Json(json!({ "workspace_id": caller.workspace_id, "budgets": budgets })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn create_budget(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateBudgetBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Budgets) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let input = CreateBudgetPolicyInput {
        name: body.name,
        audience_type: body.audience_type,
        audience_targets: body.audience_targets,
        scope: body.scope,
        per: body.per,
        coverage: body.coverage,
        models: body.models,
        vendors: body.vendors,
        input_price_floor_micros: body.input_price_floor_micros,
        monthly_limit_micros: body.monthly_limit_micros,
        enabled: body.enabled,
    };
    match state
        .db
        .billing_create_budget_policy(&caller.workspace_id, &input)
    {
        Ok(policy) => (StatusCode::CREATED, Json(policy)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn patch_budget(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(policy_id): Path<String>,
    Json(body): Json<PatchBudgetBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Budgets) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let patch = UpdateBudgetPolicyInput {
        name: body.name.map(Some),
        audience_type: body.audience_type,
        audience_targets: body.audience_targets,
        scope: body.scope,
        per: body.per,
        coverage: body.coverage,
        models: body.models,
        vendors: body.vendors,
        input_price_floor_micros: body.input_price_floor_micros.map(Some),
        monthly_limit_micros: body.monthly_limit_micros,
        enabled: body.enabled,
    };
    match state
        .db
        .billing_update_budget_policy(&caller.workspace_id, &policy_id, &patch)
    {
        Ok(Some(policy)) => (StatusCode::OK, Json(policy)).into_response(),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Budget policy not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

async fn delete_budget(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(policy_id): Path<String>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Budgets) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state
        .db
        .billing_delete_budget_policy(&caller.workspace_id, &policy_id)
    {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "policy_id": policy_id })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Budget policy not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
struct CreateApiKeyBody {
    name: String,
    #[serde(default = "default_account_kind")]
    account_kind: ApiKeyAccountKind,
    #[serde(default = "default_permission_level")]
    permission_level: ApiKeyPermissionLevel,
    #[serde(default)]
    scopes: Vec<ApiKeyResourceScope>,
    #[serde(default)]
    expires_in_days: Option<u32>,
    #[serde(default)]
    expires_at_ms: Option<i64>,
}

fn default_account_kind() -> ApiKeyAccountKind {
    ApiKeyAccountKind::Personal
}

fn default_permission_level() -> ApiKeyPermissionLevel {
    ApiKeyPermissionLevel::All
}

async fn list_api_keys(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::SelfKeys) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state.db.billing_list_api_keys(&caller.workspace_id) {
        Ok(api_keys) => (
            StatusCode::OK,
            Json(json!({ "workspace_id": caller.workspace_id, "api_keys": api_keys })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn create_api_key(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateApiKeyBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::SelfKeys) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_at_ms = match (body.expires_at_ms, body.expires_in_days) {
        (Some(ts), _) => {
            if ts <= now_ms {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_expiration",
                    "expires_at_ms must be in the future",
                );
            }
            Some(ts)
        }
        (None, Some(days)) => {
            if !(1..=365).contains(&days) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_expiration",
                    "expires_in_days must be between 1 and 365",
                );
            }
            Some(now_ms.saturating_add(i64::from(days).saturating_mul(86_400_000)))
        }
        (None, None) => None,
    };

    // Enforce strict monotonic attenuation whenever the caller authenticates via a scoped API key:
    // a child key can never broaden permission level, scopes, account kind, or expiration beyond its parent.
    if let Some(ref parent_key) = caller.scoped_key {
        if parent_key.account_kind == ApiKeyAccountKind::ServiceAccount
            && body.account_kind != ApiKeyAccountKind::ServiceAccount
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "insufficient_scope",
                "Service-account API keys cannot mint personal API keys",
            );
        }

        if let Some(parent_exp) = parent_key.expires_at_ms
            && (expires_at_ms.is_none() || expires_at_ms.is_some_and(|exp| exp > parent_exp))
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "insufficient_scope",
                "Child API key expiration cannot exceed parent API key expiration",
            );
        }

        if parent_key.permission_level != ApiKeyPermissionLevel::All {
            match body.permission_level {
                ApiKeyPermissionLevel::All => {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "insufficient_scope",
                        "Scoped API key cannot mint an `all` permission API key",
                    );
                }
                ApiKeyPermissionLevel::ReadOnly => {
                    let can_grant_read_only =
                        parent_key.permission_level == ApiKeyPermissionLevel::ReadOnly
                            || (parent_key.scopes.contains(&ApiKeyResourceScope::ModelsRead)
                                && parent_key.scopes.contains(&ApiKeyResourceScope::UsageRead));
                    if !can_grant_read_only {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "insufficient_scope",
                            "Parent API key lacks scopes required to mint a `read_only` API key",
                        );
                    }
                }
                ApiKeyPermissionLevel::Restricted => {
                    let all_scopes_permitted =
                        body.scopes
                            .iter()
                            .all(|req_scope| match parent_key.permission_level {
                                ApiKeyPermissionLevel::All => true,
                                ApiKeyPermissionLevel::ReadOnly => req_scope.is_read_only_allowed(),
                                ApiKeyPermissionLevel::Restricted => {
                                    parent_key.scopes.contains(req_scope)
                                }
                            });
                    if !all_scopes_permitted {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "insufficient_scope",
                            "Requested scopes exceed parent API key scopes",
                        );
                    }
                }
            }
        }
    }

    let input = CreateApiKeyInput {
        workspace_id: caller.workspace_id.clone(),
        owner_user_id: caller.user_id,
        account_kind: body.account_kind,
        name: body.name,
        permission_level: body.permission_level,
        scopes: body.scopes,
        expires_at_ms,
    };
    match state.db.billing_create_api_key(&input) {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn revoke_api_key(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(key_id): Path<String>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::SelfKeys) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let is_workspace_owner = state
        .db
        .billing_get_workspace(&caller.workspace_id)
        .ok()
        .flatten()
        .is_some_and(|ws| ws.owner_user_id == caller.user_id);
    let key_is_all_privileged = caller
        .scoped_key
        .as_ref()
        .is_some_and(|k| k.permission_level == ApiKeyPermissionLevel::All);
    let can_revoke_any_workspace_key = caller.is_admin
        || (is_workspace_owner && (caller.scoped_key.is_none() || key_is_all_privileged));
    let require_owner = !can_revoke_any_workspace_key;

    let now_ms = chrono::Utc::now().timestamp_millis();
    match state.db.billing_revoke_api_key_for_caller(
        &caller.workspace_id,
        &key_id,
        caller.user_id,
        require_owner,
        now_ms,
    ) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "key_id": key_id, "revoked_at_ms": now_ms })),
        )
            .into_response(),
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "API key not found"),
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
struct CustomCostBody {
    input_per_million_micros: i64,
    output_per_million_micros: i64,
    #[serde(default)]
    reasoning_per_million_micros: Option<i64>,
    #[serde(default)]
    cache_read_per_million_micros: i64,
    #[serde(default)]
    cache_write_5m_per_million_micros: i64,
    #[serde(default)]
    cache_write_1h_per_million_micros: i64,
}

#[derive(Debug, Deserialize)]
struct UpsertByokBody {
    slug: String,
    provider_kind: String,
    #[serde(default)]
    display_name: Option<String>,
    base_url: String,
    #[serde(default)]
    api_key_secret: Option<String>,
    #[serde(default)]
    send_identity: bool,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    custom_cost: Option<CustomCostBody>,
    #[serde(default = "default_true")]
    enabled: bool,
}

async fn list_byok_providers(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Providers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state.db.billing_list_byok_providers(&caller.workspace_id) {
        Ok(providers) => (
            StatusCode::OK,
            Json(json!({ "workspace_id": caller.workspace_id, "providers": providers })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn upsert_byok_provider(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpsertByokBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Providers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if let Err(reason) = crate::security::ssrf::validate_outbound_url(
        &body.base_url,
        state.config.ssrf_allow_private_nets,
    )
    .await
    {
        return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason);
    }
    let custom_cost = body.custom_cost.map(|c| ModelCostOverride {
        input_per_million_micros: c.input_per_million_micros,
        output_per_million_micros: c.output_per_million_micros,
        reasoning_per_million_micros: c.reasoning_per_million_micros,
        cache_read_per_million_micros: c.cache_read_per_million_micros,
        cache_write_5m_per_million_micros: c.cache_write_5m_per_million_micros,
        cache_write_1h_per_million_micros: c.cache_write_1h_per_million_micros,
        long_context: None,
    });
    let input = UpsertByokProviderInput {
        workspace_id: caller.workspace_id.clone(),
        slug: body.slug,
        provider_kind: body.provider_kind,
        display_name: body.display_name,
        base_url: body.base_url,
        api_key_secret: body.api_key_secret,
        send_identity: body.send_identity,
        models: body.models,
        custom_cost,
        enabled: body.enabled,
    };
    match state.db.billing_upsert_byok_provider(&input) {
        Ok(provider) => (StatusCode::CREATED, Json(provider)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn delete_byok_provider(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Providers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    match state
        .db
        .billing_delete_byok_provider(&caller.workspace_id, &slug)
    {
        Ok(true) => (StatusCode::OK, Json(json!({ "ok": true, "slug": slug }))).into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "BYOK provider not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}
