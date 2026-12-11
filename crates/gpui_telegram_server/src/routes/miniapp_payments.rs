//! Canonical HTTP routes for Fabushi MiniApp Dual-Rail Payments, Merchant Onboarding,
//! Settlement Ledger, Payouts, Tamper-Proof `pay_token` Checkout, SSRF-Safe `pre_checkout`
//! & Signed Merchant Webhooks, Refunds, and Verified Fiat PSP Webhook Fulfillment.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use fabushi_subscription::miniapp_auth::derive_miniapp_openid;
use fabushi_subscription::miniapp_entitlement::{
    MiniAppEntitlementClaims, clamp_entitlement_lease_secs, sign_miniapp_entitlement_token,
};
use fabushi_subscription::miniapp_payments::{
    MiniAppOrderStatus, MiniAppPayTokenClaims, MiniAppPaymentRail, MiniAppPlatform,
    normalize_payment_currency, require_rail_allowed, resolve_allowed_payment_rails,
    sign_merchant_webhook, sign_miniapp_pay_token, verify_miniapp_pay_token,
};
use fabushi_subscription::payments::alipay::{
    alipay_canonical_sign_content, alipay_sign_rsa2, parse_alipay_amount_cents,
};
use fabushi_subscription::payments::wechat::{
    wechat_canonical_request_message, wechat_sign_rsa_sha256,
};
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    CancelMiniAppOrderRequest, CreateMiniAppOrderRequest, CreateMiniAppOrderResponse,
    MerchantPaymentWebhookEvent, MerchantPayoutRequest, MerchantRegisterRequest,
    MiniAppEntitlementIssueRequest, MiniAppEntitlementKind, MiniAppEntitlementResponse,
    MiniAppOrderDetailResponse, PayMiniAppOrderRequest, PayMiniAppOrderResponse,
    PreCheckoutCallbackPayload, PreCheckoutCallbackResponse, RefundMiniAppOrderRequest,
};
use gpui_telegram_proto::miniapp_package_contracts::{AppPricingModel, FabushiAppManifestV1};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::db::miniapp_auth_payments_store::{
    CreatePaymentOrderInput, MiniAppCredentialRecord, MiniAppPaymentOrderRecord, MiniAppStoreError,
    MiniAppWebhookDeliveryRecord, RefundOrderInput, decrypt_webhook_secret,
};
use crate::routes::billing::{env_non_empty, sha256_hex};
use crate::routes::err_resp;
use crate::routes::miniapp_auth::{
    map_miniapp_store_err, validate_app_id, validate_merchant_callback_url,
    verify_merchant_app_credentials,
};
use crate::server::{AppState, AuthBearer, OptionalAuthBearer, sync_mem_user_to_db};

const MAX_PAYMENT_BODY_BYTES: usize = 128 * 1024;
const DEFAULT_ORDER_TTL_SECS: i64 = 1800;
const MIN_ORDER_TTL_SECS: i64 = 60;
const MAX_ORDER_TTL_SECS: i64 = 86_400;
const MAX_CALLBACK_RESPONSE_BYTES: usize = 64 * 1024;
const PRIVATE_NO_STORE: &str = "private, no-store";

/// Builds the Axum router for MiniApp Merchant & Dual-Rail Payment routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/fabushi/merchants/register",
            post(merchants_register).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route("/api/v1/fabushi/merchants/me", get(merchants_me))
        .route("/api/v1/fabushi/merchants/ledger", get(merchants_ledger))
        .route(
            "/api/v1/fabushi/merchants/payouts",
            get(merchants_payouts_list)
                .post(merchants_payouts_create)
                .layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/entitlement",
            post(apps_issue_entitlement).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/payments/orders",
            post(payments_create_order).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/payments/orders/{order_id}",
            get(payments_get_order),
        )
        .route(
            "/api/v1/fabushi/apps/payments/orders/{order_id}/pay",
            post(payments_pay_order).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/payments/orders/{order_id}/cancel",
            post(payments_cancel_order).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/payments/refunds",
            post(payments_refund_order).layer(DefaultBodyLimit::max(MAX_PAYMENT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/payments/webhooks/{order_id}",
            get(payments_webhooks_list).post(payments_webhooks_redeliver),
        )
}

fn with_no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_NO_STORE),
    );
    resp
}

fn format_minor_decimal_2(minor: i64) -> String {
    let clamped = minor.max(0);
    format!("{}.{:02}", clamped / 100, clamped % 100)
}

fn extract_merchant_secret_header(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers
        .get("x-fabushi-app-secret")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(val.to_string());
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| s.starts_with("fb_app_"))
        {
            return Some(tok.to_string());
        }
    }
    None
}

fn try_authenticate_merchant_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<MiniAppCredentialRecord>, Response> {
    let app_id = headers
        .get("x-fabushi-app-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let secret = extract_merchant_secret_header(headers);
    match (app_id, secret) {
        (Some(aid), Some(sec)) => Ok(Some(verify_merchant_app_credentials(state, aid, &sec)?)),
        (None, None) => Ok(None),
        _ => Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_app_credentials",
            "Both X-Fabushi-App-Id and X-Fabushi-App-Secret (or Bearer fb_app_*) are required",
        )),
    }
}

async fn validate_callback_url_with_dns(
    raw: &str,
    allow_private_nets: bool,
) -> Result<String, Response> {
    let normalized = validate_merchant_callback_url(raw, allow_private_nets)?;
    crate::security::ssrf::validate_outbound_url(&normalized, allow_private_nets)
        .await
        .map_err(|e| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "ssrf_blocked_url",
                &format!("Callback URL blocked by SSRF DNS policy: {e}"),
            )
        })?;
    Ok(normalized)
}

fn build_order_detail_response(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    platform: MiniAppPlatform,
    buyer_stars_balance: Option<i64>,
) -> MiniAppOrderDetailResponse {
    let (_, app_title_opt) = state
        .db
        .miniapp_resolve_app_owner_and_title(&order.app_id)
        .unwrap_or((None, None));
    let app_name = app_title_opt.unwrap_or_else(|| order.app_id.clone());
    let merchant_name = state
        .db
        .miniapp_get_merchant_by_id(&order.merchant_id)
        .ok()
        .flatten()
        .map(|m| m.merchant_name)
        .unwrap_or_else(|| order.merchant_id.clone());
    let allowed_rails =
        resolve_allowed_payment_rails(platform, order.goods_type, &order.currency)
            .unwrap_or_default();

    MiniAppOrderDetailResponse {
        order_id: order.order_id.clone(),
        app_id: order.app_id.clone(),
        app_name,
        merchant_id: order.merchant_id.clone(),
        merchant_name,
        out_trade_no: order.out_trade_no.clone(),
        title: order.title.clone(),
        description: order.description.clone(),
        status: order.status,
        amount_minor: order.amount_minor,
        currency: order.currency.clone(),
        goods_type: order.goods_type,
        line_items: order.line_items.clone(),
        allowed_rails,
        selected_rail: order.selected_rail,
        buyer_stars_balance,
        refunded_minor: order.refunded_minor,
        receipt_id: order.receipt_id.clone(),
        is_subscription: order.is_subscription,
        expires_at_ms: order.expires_at_ms,
        paid_at_ms: order.paid_at_ms,
        created_at_ms: order.created_at_ms,
    }
}

pub(crate) fn sign_pay_token_claims_for_order(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    now_secs: i64,
) -> Result<String, String> {
    let exp = (order.expires_at_ms / 1000).max(now_secs + 60);
    let claims = MiniAppPayTokenClaims {
        order_id: order.order_id.clone(),
        app_id: order.app_id.clone(),
        merchant_id: order.merchant_id.clone(),
        amount_minor: order.amount_minor,
        currency: order.currency.clone(),
        goods_type: order.goods_type,
        iat: now_secs,
        exp,
    };
    sign_miniapp_pay_token(&state.billing_actor_signer, &claims).map_err(|e| e.to_string())
}

fn sign_pay_token_for_order(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    now_secs: i64,
) -> Result<String, Response> {
    sign_pay_token_claims_for_order(state, order, now_secs)
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "pay_token_sign_failed", &e))
}

// ---------------------------------------------------------------------------
// Merchant Endpoints
// ---------------------------------------------------------------------------

/// `POST /api/v1/fabushi/merchants/register` — registers or updates a MiniApp merchant profile.
async fn merchants_register(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MerchantRegisterRequest>,
) -> Response {
    let name = req.merchant_name.trim();
    if name.is_empty() || name.len() > 120 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_merchant_name",
            "merchant_name must be 1..=120 characters",
        );
    }
    let settlement_currency = match normalize_payment_currency(&req.settlement_currency) {
        Ok(c) => c,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_currency",
                &e.to_string(),
            );
        }
    };
    let webhook_url = match req
        .webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            match validate_callback_url_with_dns(raw, state.config.ssrf_allow_private_nets).await {
                Ok(u) => Some(u),
                Err(r) => return r,
            }
        }
        None => None,
    };
    let developer_org_id = req
        .developer_org_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("org_u{}", auth.user_id.0));
    if developer_org_id.len() > 128 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_org_id",
            "developer_org_id exceeds 128 characters",
        );
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    match state.db.miniapp_upsert_merchant(
        auth.user_id,
        &developer_org_id,
        name,
        &settlement_currency,
        req.contact_email.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.payout_destination
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        webhook_url.as_deref(),
        now_ms,
    ) {
        Ok(profile) => with_no_store((StatusCode::OK, Json(profile)).into_response()),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// `GET /api/v1/fabushi/merchants/me` — returns caller's merchant profile & balances.
async fn merchants_me(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.miniapp_get_merchant_by_owner(auth.user_id) {
        Ok(Some(profile)) => with_no_store((StatusCode::OK, Json(profile)).into_response()),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "merchant_not_found",
            "Merchant account is not registered for this user",
        ),
        Err(e) => map_miniapp_store_err(e),
    }
}

#[derive(Debug, Default, Deserialize)]
struct LedgerQuery {
    limit: Option<usize>,
}

/// `GET /api/v1/fabushi/merchants/ledger` — returns merchant settlement & refund ledger entries.
async fn merchants_ledger(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<LedgerQuery>,
) -> Response {
    let merchant = match state.db.miniapp_get_merchant_by_owner(auth.user_id) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "merchant_not_found",
                "Merchant account is not registered for this user",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    match state
        .db
        .miniapp_list_merchant_ledger(&merchant.merchant_id, q.limit.unwrap_or(50))
    {
        Ok(ledger) => with_no_store((StatusCode::OK, Json(ledger)).into_response()),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// `GET /api/v1/fabushi/merchants/payouts` — lists merchant payouts.
async fn merchants_payouts_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<LedgerQuery>,
) -> Response {
    let merchant = match state.db.miniapp_get_merchant_by_owner(auth.user_id) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "merchant_not_found",
                "Merchant account is not registered for this user",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    match state
        .db
        .miniapp_list_merchant_payouts(&merchant.merchant_id, q.limit.unwrap_or(50))
    {
        Ok(payouts) => with_no_store(
            (
                StatusCode::OK,
                Json(json!({
                    "merchant_id": merchant.merchant_id,
                    "available_balance_minor": merchant.available_balance_minor,
                    "payouts": payouts,
                })),
            )
                .into_response(),
        ),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// `POST /api/v1/fabushi/merchants/payouts` — requests a balance payout from available funds.
async fn merchants_payouts_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<MerchantPayoutRequest>,
) -> Response {
    let merchant = match state.db.miniapp_get_merchant_by_owner(auth.user_id) {
        Ok(Some(m)) => m,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "merchant_not_found",
                "Merchant account is not registered for this user",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    let currency = match normalize_payment_currency(&req.currency) {
        Ok(c) => c,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_currency",
                &e.to_string(),
            );
        }
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state.db.miniapp_create_merchant_payout(
        &merchant.merchant_id,
        req.amount_minor,
        &currency,
        req.destination.as_deref(),
        req.idempotency_key.as_deref(),
        now_ms,
    ) {
        Ok(payout) => with_no_store((StatusCode::OK, Json(payout)).into_response()),
        Err(e) => map_miniapp_store_err(e),
    }
}

// ---------------------------------------------------------------------------
// Order Creation, Authoritative Inspection, Checkout & Cancellation
// ---------------------------------------------------------------------------

/// `POST /api/v1/fabushi/apps/payments/orders` — merchant server-to-server order creation
/// returning a platform ES256 signed `pay_token` JWS.
async fn payments_create_order(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateMiniAppOrderRequest>,
) -> Response {
    let app_id = match validate_app_id(&req.app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let secret = req
        .app_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| extract_merchant_secret_header(&headers))
        .unwrap_or_default();
    let cred = match verify_merchant_app_credentials(&state, &app_id, &secret) {
        Ok(c) => c,
        Err(r) => return r,
    };

    let merchant = if let Some(ref mid) = cred.merchant_id {
        match state.db.miniapp_get_merchant_by_id(mid) {
            Ok(m) => m,
            Err(e) => return map_miniapp_store_err(e),
        }
    } else {
        match state
            .db
            .miniapp_get_merchant_by_owner(gpui_telegram_core::types::UserId(
                cred.owner_user_id.max(0) as u64,
            )) {
            Ok(m) => m,
            Err(e) => return map_miniapp_store_err(e),
        }
    };
    let Some(merchant) = merchant else {
        return err_resp(
            StatusCode::FORBIDDEN,
            "merchant_not_registered",
            "App owner must register a merchant account via POST /api/v1/fabushi/merchants/register first",
        );
    };

    let out_trade_no = req.out_trade_no.trim();
    if out_trade_no.is_empty() || out_trade_no.len() > 128 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_out_trade_no",
            "out_trade_no must be 1..=128 characters",
        );
    }
    let title = req.title.trim();
    if title.is_empty() || title.len() > 200 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_title",
            "Order title must be 1..=200 characters",
        );
    }
    if req.amount_minor <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_amount",
            "amount_minor must be strictly positive",
        );
    }
    let currency = match normalize_payment_currency(&req.currency) {
        Ok(c) => c,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_currency", &e.to_string()),
    };

    if !req.line_items.is_empty() {
        let mut sum: i64 = 0;
        for item in &req.line_items {
            if item.label.trim().is_empty() || item.quantity == 0 || item.unit_amount_minor < 0 {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_line_item",
                    "Each line item must have non-empty label, positive quantity, and non-negative unit_amount_minor",
                );
            }
            let expected_total = item
                .unit_amount_minor
                .checked_mul(i64::from(item.quantity));
            if expected_total != Some(item.total_amount_minor) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_line_item",
                    "line item total_amount_minor must equal unit_amount_minor * quantity",
                );
            }
            sum = match sum.checked_add(item.total_amount_minor) {
                Some(v) => v,
                None => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_amount",
                        "Line items total overflow",
                    );
                }
            };
        }
        if sum != req.amount_minor {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "amount_mismatch",
                "Sum of line_items total_amount_minor must equal order amount_minor",
            );
        }
    }

    let notify_url = match req
        .notify_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            match validate_callback_url_with_dns(raw, state.config.ssrf_allow_private_nets).await {
                Ok(u) => Some(u),
                Err(r) => return r,
            }
        }
        None => None,
    };
    let pre_checkout_url = match req
        .pre_checkout_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            match validate_callback_url_with_dns(raw, state.config.ssrf_allow_private_nets).await {
                Ok(u) => Some(u),
                Err(r) => return r,
            }
        }
        None => None,
    };

    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let ttl_secs = req
        .ttl_secs
        .unwrap_or(DEFAULT_ORDER_TTL_SECS)
        .clamp(MIN_ORDER_TTL_SECS, MAX_ORDER_TTL_SECS);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1000;
    let expires_at_ms = now_ms.saturating_add(ttl_secs * 1000);
    let metadata_json = req
        .metadata
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());

    let (order, created_new) = match state
        .db
        .miniapp_create_payment_order(CreatePaymentOrderInput {
            app_id: &app_id,
            merchant_id: &merchant.merchant_id,
            out_trade_no,
            idempotency_key,
            title,
            description: req.description.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            goods_type: req.goods_type,
            currency: &currency,
            amount_minor: req.amount_minor,
            fee_bps: merchant.fee_bps,
            buyer_open_id: req
                .buyer_open_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            line_items: &req.line_items,
            pre_checkout_url: pre_checkout_url.as_deref(),
            notify_url: notify_url.as_deref(),
            metadata_json: metadata_json.as_deref(),
            is_subscription: req.is_subscription,
            subscription_period_secs: req.subscription_period_secs,
            expires_at_ms,
            now_ms,
        }) {
        Ok(res) => res,
        Err(e) => return map_miniapp_store_err(e),
    };

    let pay_token = match sign_pay_token_for_order(&state, &order, now_secs) {
        Ok(t) => t,
        Err(r) => return r,
    };

    let status_code = if created_new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    with_no_store(
        (
            status_code,
            Json(CreateMiniAppOrderResponse {
                order_id: order.order_id,
                app_id: order.app_id,
                merchant_id: order.merchant_id,
                out_trade_no: order.out_trade_no,
                status: order.status,
                amount_minor: order.amount_minor,
                currency: order.currency,
                goods_type: order.goods_type,
                pay_token,
                expires_at_ms: order.expires_at_ms,
                created_at_ms: order.created_at_ms,
            }),
        )
            .into_response(),
    )
}

#[derive(Debug, Default, Deserialize)]
struct GetOrderQuery {
    platform: Option<String>,
    #[serde(alias = "payToken")]
    pay_token: Option<String>,
}

/// `GET /api/v1/fabushi/apps/payments/orders/{order_id}` — returns the authoritative server-side
/// order summary (with compliance-filtered `allowed_rails` and buyer's Stars balance) for either
/// the authenticated host buyer or the owning merchant.
async fn payments_get_order(
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
    Query(q): Query<GetOrderQuery>,
) -> Response {
    let merchant_cred = match try_authenticate_merchant_headers(&state, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if opt_auth.is_none() && merchant_cred.is_none() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Host AuthBearer or merchant app credentials are required",
        );
    }

    let mut order = match state.db.miniapp_get_payment_order(order_id.trim()) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "MiniApp payment order not found",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1000;
    if now_ms >= order.expires_at_ms
        && matches!(
            order.status,
            MiniAppOrderStatus::Created
                | MiniAppOrderStatus::PendingPay
                | MiniAppOrderStatus::PreCheckout
        )
    {
        if let Ok(expired) = state.db.miniapp_transition_order_status(
            &order.order_id,
            &[
                MiniAppOrderStatus::Created,
                MiniAppOrderStatus::PendingPay,
                MiniAppOrderStatus::PreCheckout,
            ],
            MiniAppOrderStatus::Expired,
            None,
            None,
            None,
            now_ms,
        ) {
            order = expired;
        }
    }

    if let Some(ref raw_pt) = q
        .pay_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let jwks = state.billing_actor_signer.jwks();
        let claims = match verify_miniapp_pay_token(&jwks, raw_pt, now_secs) {
            Ok(c) => c,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_pay_token",
                    &format!("pay_token verification failed: {e}"),
                );
            }
        };
        if claims.order_id != order.order_id
            || claims.app_id != order.app_id
            || claims.merchant_id != order.merchant_id
            || claims.amount_minor != order.amount_minor
            || claims.currency != order.currency
            || claims.goods_type != order.goods_type
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "pay_token_mismatch",
                "pay_token claims do not match authoritative order record",
            );
        }
    }

    let platform = q
        .platform
        .as_deref()
        .and_then(|s| MiniAppPlatform::from_str(s).ok())
        .unwrap_or(MiniAppPlatform::Desktop);

    let buyer_stars_balance = if let Some(cred) = merchant_cred {
        if cred.app_id != order.app_id {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Order does not belong to authenticated MiniApp credentials",
            );
        }
        None
    } else if let Some(auth) = opt_auth {
        let caller_merchant_id = state
            .db
            .miniapp_get_merchant_by_owner(auth.user_id)
            .ok()
            .flatten()
            .map(|m| m.merchant_id);
        let is_merchant_owner = caller_merchant_id.as_deref() == Some(order.merchant_id.as_str());

        if !is_merchant_owner {
            if let Some(existing_buyer) = order.buyer_user_id {
                if existing_buyer != auth.user_id {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Order belongs to another user",
                    );
                }
            }
            if let Some(ref bound_oid) = order.buyer_open_id {
                let caller_oid = derive_miniapp_openid(
                    &state.miniapp_identity_secret,
                    &order.app_id,
                    auth.user_id.0,
                );
                if bound_oid != &caller_oid {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Order is bound to a different buyer openid",
                    );
                }
            }
        }
        if state.db.get_user(auth.user_id).ok().flatten().is_none() {
            let _ = sync_mem_user_to_db(&state, auth.user_id);
        }
        state
            .db
            .get_wallet_balance(auth.user_id)
            .ok()
            .map(|w| w.stars_balance)
    } else {
        None
    };

    let detail = build_order_detail_response(&state, &order, platform, buyer_stars_balance);
    with_no_store((StatusCode::OK, Json(detail)).into_response())
}

/// Executes an SSRF-hardened signed `pre_checkout` callback against the merchant backend.
async fn execute_pre_checkout_callback(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    cred: &MiniAppCredentialRecord,
    url: &str,
    buyer_open_id: &str,
    rail: MiniAppPaymentRail,
) -> Result<(), Response> {
    let validated = crate::security::ssrf::validate_outbound_url(
        url,
        state.config.ssrf_allow_private_nets,
    )
    .await
    .map_err(|e| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "ssrf_blocked_url",
            &format!("pre_checkout_url blocked by SSRF policy: {e}"),
        )
    })?;
    if !state.config.ssrf_allow_private_nets && validated.url.scheme() != "https" {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "ssrf_blocked_url",
            "pre_checkout_url must use https://",
        ));
    }

    let wh_secret = decrypt_webhook_secret(
        &state.miniapp_identity_secret,
        &order.app_id,
        &cred.webhook_secret_enc,
    )
    .map_err(map_miniapp_store_err)?;

    let now_secs = chrono::Utc::now().timestamp();
    let event_id = format!("evt_pre_{}", Uuid::new_v4().simple());
    let payload = PreCheckoutCallbackPayload {
        event_id: event_id.clone(),
        order_id: order.order_id.clone(),
        app_id: order.app_id.clone(),
        merchant_id: order.merchant_id.clone(),
        out_trade_no: order.out_trade_no.clone(),
        buyer_open_id: buyer_open_id.to_string(),
        amount_minor: order.amount_minor,
        currency: order.currency.clone(),
        rail,
        goods_type: order.goods_type,
        timestamp_secs: now_secs,
    };
    let body_bytes = serde_json::to_vec(&payload).map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialization_error",
            &e.to_string(),
        )
    })?;
    let sig = sign_merchant_webhook(&wh_secret, now_secs, &body_bytes).map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "webhook_sign_failed",
            &e.to_string(),
        )
    })?;

    let client = crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        Duration::from_secs(3),
        Duration::from_secs(10),
    )
    .map_err(|e| {
        err_resp(
            StatusCode::BAD_GATEWAY,
            "pre_checkout_failed",
            &format!("Failed creating SSRF-safe pre_checkout client: {e}"),
        )
    })?;

    let resp = client
        .post(validated.url.clone())
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Fabushi-Timestamp", now_secs.to_string())
        .header("X-Fabushi-Signature", sig)
        .header("X-Fabushi-Event-Id", event_id)
        .body(body_bytes)
        .send()
        .await
        .map_err(|e| {
            err_resp(
                StatusCode::BAD_GATEWAY,
                "pre_checkout_failed",
                &format!("Merchant pre_checkout request failed: {e}"),
            )
        })?;

    let status = resp.status();
    let resp_bytes =
        crate::security::ssrf::read_response_bytes_bounded(resp, MAX_CALLBACK_RESPONSE_BYTES)
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, "pre_checkout_failed", &e))?;

    if !status.is_success() {
        return Err(err_resp(
            StatusCode::CONFLICT,
            "pre_checkout_rejected",
            &format!("Merchant pre_checkout returned HTTP {}", status.as_u16()),
        ));
    }

    let parsed: PreCheckoutCallbackResponse =
        serde_json::from_slice(&resp_bytes).map_err(|e| {
            err_resp(
                StatusCode::BAD_GATEWAY,
                "pre_checkout_invalid_response",
                &format!("Malformed merchant pre_checkout JSON response: {e}"),
            )
        })?;
    if !parsed.ok {
        let msg = parsed
            .error_message
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Merchant rejected order during pre_checkout");
        return Err(err_resp(
            StatusCode::CONFLICT,
            "pre_checkout_rejected",
            msg,
        ));
    }
    Ok(())
}

struct FiatCheckoutArtifacts {
    checkout_url: Option<String>,
    qr_code_url: Option<String>,
    client_secret: Option<String>,
    order_string: Option<String>,
}

async fn initiate_fiat_checkout_for_order(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    rail: MiniAppPaymentRail,
    return_url: Option<&str>,
) -> Result<FiatCheckoutArtifacts, Response> {
    let base_url = state.config.normalized_public_base_url();
    match rail {
        MiniAppPaymentRail::Alipay => {
            let private_key = env_non_empty("ALIPAY_PRIVATE_KEY").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "alipay_not_configured",
                    "Alipay signing key (ALIPAY_PRIVATE_KEY) is not configured",
                )
            })?;
            let alipay_app_id =
                env_non_empty("ALIPAY_APP_ID").unwrap_or_else(|| "fabushi_miniapp".to_string());
            let notify_url = format!("{base_url}/api/v1/billing/webhooks/alipay");
            let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let biz_content = json!({
                "out_trade_no": order.order_id,
                "total_amount": format_minor_decimal_2(order.amount_minor),
                "subject": order.title,
                "product_code": "FAST_INSTANT_TRADE_PAY",
            })
            .to_string();
            let mut params = BTreeMap::new();
            params.insert("app_id".to_string(), alipay_app_id);
            params.insert("biz_content".to_string(), biz_content);
            params.insert("charset".to_string(), "utf-8".to_string());
            params.insert("format".to_string(), "JSON".to_string());
            params.insert("method".to_string(), "alipay.trade.page.pay".to_string());
            params.insert("notify_url".to_string(), notify_url);
            params.insert("sign_type".to_string(), "RSA2".to_string());
            params.insert("timestamp".to_string(), timestamp);
            params.insert("version".to_string(), "1.0".to_string());
            let canonical = alipay_canonical_sign_content(&params);
            let signature = alipay_sign_rsa2(&canonical, &private_key).map_err(|e| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "alipay_not_configured",
                    &format!("Alipay private key error: {e}"),
                )
            })?;
            params.insert("sign".to_string(), signature);
            let order_string: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(params.iter())
                .finish();
            let checkout_url = format!("https://openapi.alipay.com/gateway.do?{order_string}");
            Ok(FiatCheckoutArtifacts {
                checkout_url: Some(checkout_url),
                qr_code_url: None,
                client_secret: None,
                order_string: Some(order_string),
            })
        }
        MiniAppPaymentRail::Wechat => {
            let mch_id = env_non_empty("WECHAT_MCH_ID").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "wechat_not_configured",
                    "WeChat Pay merchant id (WECHAT_MCH_ID) is not configured",
                )
            })?;
            let private_key = env_non_empty("WECHAT_PRIVATE_KEY").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "wechat_not_configured",
                    "WeChat Pay private key (WECHAT_PRIVATE_KEY) is not configured",
                )
            })?;
            let wx_app_id = env_non_empty("WECHAT_APP_ID").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "wechat_not_configured",
                    "WeChat Pay app id (WECHAT_APP_ID) is not configured",
                )
            })?;
            let serial_no = env_non_empty("WECHAT_SERIAL_NO").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "wechat_not_configured",
                    "WeChat Pay certificate serial number (WECHAT_SERIAL_NO) is not configured",
                )
            })?;
            let now_secs = chrono::Utc::now().timestamp();
            let notify_url = format!("{base_url}/api/v1/billing/webhooks/wechat");
            let req_body = json!({
                "appid": wx_app_id,
                "mchid": mch_id,
                "description": order.title,
                "out_trade_no": order.order_id,
                "notify_url": notify_url,
                "amount": { "total": order.amount_minor, "currency": order.currency },
            })
            .to_string();
            let nonce = Uuid::new_v4().simple().to_string();
            let canonical = wechat_canonical_request_message(
                "POST",
                "/v3/pay/transactions/native",
                &now_secs.to_string(),
                &nonce,
                &req_body,
            );
            let signature = wechat_sign_rsa_sha256(&canonical, &private_key).map_err(|e| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "wechat_not_configured",
                    &format!("WeChat Pay private key error: {e}"),
                )
            })?;

            let api_base = env_non_empty("WECHAT_API_BASE")
                .unwrap_or_else(|| "https://api.mch.weixin.qq.com".to_string());
            let auth_header = format!(
                "WECHATPAY2-SHA256-RSA2048 mchid=\"{mch_id}\",nonce_str=\"{nonce}\",signature=\"{signature}\",timestamp=\"{now_secs}\",serial_no=\"{serial_no}\""
            );
            let url = format!(
                "{}/v3/pay/transactions/native",
                api_base.trim_end_matches('/')
            );
            let resp = crate::security::ssrf::shared_http_client()
                .post(url)
                .header("Authorization", auth_header)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .body(req_body)
                .send()
                .await
                .map_err(|e| {
                    err_resp(
                        StatusCode::BAD_GATEWAY,
                        "wechat_upstream_error",
                        &format!("WeChat Pay native order request failed: {e}"),
                    )
                })?;
            let status = resp.status();
            let resp_bytes = crate::security::ssrf::read_response_bytes_bounded(
                resp,
                MAX_CALLBACK_RESPONSE_BYTES,
            )
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, "wechat_upstream_error", &e))?;
            if !status.is_success() {
                return Err(err_resp(
                    StatusCode::BAD_GATEWAY,
                    "wechat_upstream_error",
                    "WeChat Pay native transaction creation failed",
                ));
            }
            let val: Value = serde_json::from_slice(&resp_bytes).unwrap_or(Value::Null);
            let qr_code_url = val
                .get("code_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    err_resp(
                        StatusCode::BAD_GATEWAY,
                        "wechat_upstream_error",
                        "WeChat Pay native transaction response missing code_url",
                    )
                })?;

            Ok(FiatCheckoutArtifacts {
                checkout_url: None,
                qr_code_url: Some(qr_code_url),
                client_secret: None,
                order_string: None,
            })
        }
        MiniAppPaymentRail::Stripe => {
            let secret_key = env_non_empty("STRIPE_SECRET_KEY").ok_or_else(|| {
                err_resp(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "stripe_not_configured",
                    "Stripe API key (STRIPE_SECRET_KEY) is not configured",
                )
            })?;
            let api_base = env_non_empty("STRIPE_API_BASE")
                .unwrap_or_else(|| "https://api.stripe.com".to_string())
                .trim_end_matches('/')
                .to_string();
            let success_url = return_url
                .map(str::to_string)
                .unwrap_or_else(|| format!("{base_url}/billing/success?order_id={}", order.order_id));
            let cancel_url = format!("{base_url}/billing/cancel?order_id={}", order.order_id);
            let form: Vec<(String, String)> = vec![
                ("mode".into(), "payment".into()),
                ("success_url".into(), success_url),
                ("cancel_url".into(), cancel_url),
                ("client_reference_id".into(), order.order_id.clone()),
                ("metadata[order_id]".into(), order.order_id.clone()),
                ("metadata[app_id]".into(), order.app_id.clone()),
                ("metadata[merchant_id]".into(), order.merchant_id.clone()),
                (
                    "line_items[0][price_data][currency]".into(),
                    order.currency.to_ascii_lowercase(),
                ),
                (
                    "line_items[0][price_data][unit_amount]".into(),
                    order.amount_minor.to_string(),
                ),
                (
                    "line_items[0][price_data][product_data][name]".into(),
                    order.title.clone(),
                ),
                ("line_items[0][quantity]".into(), "1".into()),
            ];
            let resp = crate::security::ssrf::shared_http_client()
                .post(format!("{api_base}/v1/checkout/sessions"))
                .bearer_auth(&secret_key)
                .header("Idempotency-Key", &order.order_id)
                .form(&form)
                .send()
                .await
                .map_err(|e| {
                    err_resp(
                        StatusCode::BAD_GATEWAY,
                        "stripe_upstream_error",
                        &format!("Stripe checkout request failed: {e}"),
                    )
                })?;
            let status = resp.status();
            let resp_bytes = crate::security::ssrf::read_response_bytes_bounded(
                resp,
                MAX_CALLBACK_RESPONSE_BYTES,
            )
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, "stripe_upstream_error", &e))?;
            let payload: Value = serde_json::from_slice(&resp_bytes).unwrap_or(Value::Null);
            if !status.is_success() {
                let msg = payload
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Stripe checkout session creation failed");
                return Err(err_resp(
                    StatusCode::BAD_GATEWAY,
                    "stripe_upstream_error",
                    msg,
                ));
            }
            let checkout_url = payload
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    err_resp(
                        StatusCode::BAD_GATEWAY,
                        "stripe_upstream_error",
                        "Stripe checkout session response missing checkout url",
                    )
                })?;

            Ok(FiatCheckoutArtifacts {
                checkout_url: Some(checkout_url),
                qr_code_url: None,
                client_secret: None,
                order_string: None,
            })
        }
        MiniAppPaymentRail::Stars => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_rail",
            "Stars rail settles internally, not via fiat checkout",
        )),
    }
}

/// `POST /api/v1/fabushi/apps/payments/orders/{order_id}/pay` — executes verified `pay_token`
/// checkout, compliance rail enforcement, optional SSRF-safe `pre_checkout`, and either atomic
/// Stars settlement or real fiat checkout session initiation.
async fn payments_pay_order(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
    Json(req): Json<PayMiniAppOrderRequest>,
) -> Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1000;

    // 1. Cryptographically verify ES256 pay_token JWS (blocks tampered amount/currency/order).
    let jwks = state.billing_actor_signer.jwks();
    let claims = match verify_miniapp_pay_token(&jwks, req.pay_token.trim(), now_secs) {
        Ok(c) => c,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_pay_token",
                &format!("pay_token verification failed: {e}"),
            );
        }
    };
    if claims.order_id != order_id.trim() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "pay_token_mismatch",
            "pay_token order_id does not match URL order_id",
        );
    }

    // 2. Load authoritative server order and cross-check every signed claim.
    let order = match state.db.miniapp_get_payment_order(&claims.order_id) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "MiniApp payment order not found",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    if claims.app_id != order.app_id
        || claims.merchant_id != order.merchant_id
        || claims.amount_minor != order.amount_minor
        || claims.currency != order.currency
        || claims.goods_type != order.goods_type
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "pay_token_mismatch",
            "pay_token claims do not match authoritative order record",
        );
    }
    // 2b. Validate order lifecycle state BEFORE pre_checkout or PSP checkout initiation.
    match order.status {
        MiniAppOrderStatus::Paid => {
            if order.buyer_user_id != Some(auth.user_id) {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Order has already been paid by another user",
                );
            }
            let buyer_stars_balance_after =
                if order.selected_rail == Some(MiniAppPaymentRail::Stars) {
                    state
                        .db
                        .get_wallet_balance(auth.user_id)
                        .ok()
                        .map(|w| w.stars_balance)
                } else {
                    None
                };
            return with_no_store(
                (
                    StatusCode::OK,
                    Json(PayMiniAppOrderResponse {
                        order_id: order.order_id,
                        status: order.status,
                        rail: order.selected_rail.unwrap_or(req.rail),
                        currency: order.currency,
                        amount_minor: order.amount_minor,
                        paid_at_ms: order.paid_at_ms,
                        receipt_id: order.receipt_id,
                        checkout_url: None,
                        qr_code_url: None,
                        client_secret: None,
                        order_string: None,
                        buyer_stars_balance_after,
                    }),
                )
                    .into_response(),
            );
        }
        MiniAppOrderStatus::Closed
        | MiniAppOrderStatus::Expired
        | MiniAppOrderStatus::Refunding
        | MiniAppOrderStatus::Refunded
        | MiniAppOrderStatus::PartiallyRefunded => {
            return err_resp(
                StatusCode::CONFLICT,
                "order_not_payable",
                &format!(
                    "MiniApp payment order cannot be paid in status `{}`",
                    order.status
                ),
            );
        }
        MiniAppOrderStatus::Created
        | MiniAppOrderStatus::PendingPay
        | MiniAppOrderStatus::PreCheckout => {}
    }

    if now_ms >= order.expires_at_ms {
        let _ = state.db.miniapp_transition_order_status(
            &order.order_id,
            &[
                MiniAppOrderStatus::Created,
                MiniAppOrderStatus::PendingPay,
                MiniAppOrderStatus::PreCheckout,
            ],
            MiniAppOrderStatus::Expired,
            None,
            None,
            None,
            now_ms,
        );
        return err_resp(
            StatusCode::GONE,
            "order_expired",
            "MiniApp payment order has expired",
        );
    }

    // 3. Enforce platform + goods_type + currency compliance rail rules (fail-closed).
    if let Err(e) = require_rail_allowed(req.platform, order.goods_type, &order.currency, req.rail)
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "compliance_blocked",
            &e.to_string(),
        );
    }

    if state.db.get_user(auth.user_id).ok().flatten().is_none() {
        let _ = sync_mem_user_to_db(&state, auth.user_id);
    }
    if let Some(existing_buyer) = order.buyer_user_id {
        if existing_buyer != auth.user_id {
            return err_resp(
                StatusCode::FORBIDDEN,
                "buyer_mismatch",
                "This payment order is bound to a different buyer",
            );
        }
    }
    let caller_open_id =
        derive_miniapp_openid(&state.miniapp_identity_secret, &order.app_id, auth.user_id.0);
    if let Some(ref expected_oid) = order.buyer_open_id {
        if expected_oid != &caller_open_id {
            return err_resp(
                StatusCode::FORBIDDEN,
                "buyer_mismatch",
                "This payment order is bound to a different buyer openid",
            );
        }
    }

    // 4. Optional SSRF-safe signed merchant pre_checkout callback before debiting funds.
    {
        let cred = match state.db.miniapp_get_app_credentials(&order.app_id) {
            Ok(c) => c,
            Err(e) => return map_miniapp_store_err(e),
        };
        let pre_url = order
            .pre_checkout_url
            .clone()
            .or_else(|| cred.as_ref().and_then(|c| c.pre_checkout_url.clone()));
        if let (Some(url), Some(ref c)) = (pre_url, cred) {
            if let Err(e) = state.db.miniapp_transition_order_status(
                &order.order_id,
                &[MiniAppOrderStatus::Created, MiniAppOrderStatus::PendingPay],
                MiniAppOrderStatus::PreCheckout,
                Some(auth.user_id),
                Some(&caller_open_id),
                Some(req.rail),
                now_ms,
            ) {
                return map_miniapp_store_err(e);
            }
            if let Err(reject_resp) =
                execute_pre_checkout_callback(&state, &order, c, &url, &caller_open_id, req.rail)
                    .await
            {
                let _ = state.db.miniapp_cancel_payment_order(&order.order_id, now_ms);
                return reject_resp;
            }
        }
    }

    // 5. Dual-rail settlement or checkout initiation.
    if req.rail == MiniAppPaymentRail::Stars {
        let outcome = match state.db.miniapp_settle_stars_order_atomic(
            &order.order_id,
            auth.user_id,
            &caller_open_id,
            now_ms,
        ) {
            Ok(o) => o,
            Err(MiniAppStoreError::InsufficientFunds(m)) => {
                return err_resp(
                    StatusCode::PAYMENT_REQUIRED,
                    "insufficient_stars_balance",
                    &m,
                );
            }
            Err(e) => return map_miniapp_store_err(e),
        };

        if outcome.is_fresh_settlement {
            let _ = dispatch_signed_merchant_webhook(
                &state,
                &outcome.order,
                "payment.succeeded",
                None,
            )
            .await;
        }

        return with_no_store(
            (
                StatusCode::OK,
                Json(PayMiniAppOrderResponse {
                    order_id: outcome.order.order_id,
                    status: outcome.order.status,
                    rail: MiniAppPaymentRail::Stars,
                    currency: outcome.order.currency,
                    amount_minor: outcome.order.amount_minor,
                    paid_at_ms: outcome.order.paid_at_ms,
                    receipt_id: outcome.order.receipt_id,
                    checkout_url: None,
                    qr_code_url: None,
                    client_secret: None,
                    order_string: None,
                    buyer_stars_balance_after: Some(outcome.buyer_stars_balance_after),
                }),
            )
                .into_response(),
        );
    }

    // Fiat rail: initiate real PSP checkout session (never settled synchronously without webhook).
    let artifacts = match initiate_fiat_checkout_for_order(
        &state,
        &order,
        req.rail,
        req.return_url.as_deref(),
    )
    .await
    {
        Ok(a) => a,
        Err(r) => return r,
    };

    let updated = match state.db.miniapp_transition_order_status(
        &order.order_id,
        &[
            MiniAppOrderStatus::Created,
            MiniAppOrderStatus::PendingPay,
            MiniAppOrderStatus::PreCheckout,
        ],
        MiniAppOrderStatus::PendingPay,
        Some(auth.user_id),
        Some(&caller_open_id),
        Some(req.rail),
        now_ms,
    ) {
        Ok(o) => o,
        Err(e) => return map_miniapp_store_err(e),
    };

    with_no_store(
        (
            StatusCode::OK,
            Json(PayMiniAppOrderResponse {
                order_id: updated.order_id,
                status: updated.status,
                rail: req.rail,
                currency: updated.currency,
                amount_minor: updated.amount_minor,
                paid_at_ms: updated.paid_at_ms,
                receipt_id: updated.receipt_id,
                checkout_url: artifacts.checkout_url,
                qr_code_url: artifacts.qr_code_url,
                client_secret: artifacts.client_secret,
                order_string: artifacts.order_string,
                buyer_stars_balance_after: None,
            }),
        )
            .into_response(),
    )
}

/// `POST /api/v1/fabushi/apps/payments/orders/{order_id}/cancel` — cancels an unpaid order.
async fn payments_cancel_order(
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
    body: Bytes,
) -> Response {
    let _req: CancelMiniAppOrderRequest = if body.is_empty() {
        CancelMiniAppOrderRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed cancel request JSON: {e}"),
                );
            }
        }
    };

    let merchant_cred = match try_authenticate_merchant_headers(&state, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if opt_auth.is_none() && merchant_cred.is_none() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Host AuthBearer or merchant app credentials are required",
        );
    }

    let order = match state.db.miniapp_get_payment_order(order_id.trim()) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "MiniApp payment order not found",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };

    if let Some(cred) = merchant_cred {
        if cred.app_id != order.app_id {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Order does not belong to authenticated MiniApp credentials",
            );
        }
    } else if let Some(auth) = opt_auth {
        let is_merchant = state
            .db
            .miniapp_get_merchant_by_owner(auth.user_id)
            .ok()
            .flatten()
            .is_some_and(|m| m.merchant_id == order.merchant_id);
        if !is_merchant {
            if let Some(buyer) = order.buyer_user_id {
                if buyer != auth.user_id {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Cannot cancel another user's payment order",
                    );
                }
            } else if let Some(ref bound_oid) = order.buyer_open_id {
                let caller_oid = derive_miniapp_openid(
                    &state.miniapp_identity_secret,
                    &order.app_id,
                    auth.user_id.0,
                );
                if bound_oid != &caller_oid {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "Order is bound to a different buyer openid",
                    );
                }
            }
        }
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let cancelled = match state.db.miniapp_cancel_payment_order(&order.order_id, now_ms) {
        Ok(o) => o,
        Err(e) => return map_miniapp_store_err(e),
    };
    let detail = build_order_detail_response(&state, &cancelled, MiniAppPlatform::Desktop, None);
    with_no_store((StatusCode::OK, Json(detail)).into_response())
}

// ---------------------------------------------------------------------------
// Refunds & Merchant Webhook Delivery / Redelivery
// ---------------------------------------------------------------------------

fn resolve_merchant_id_for_caller(
    state: &AppState,
    opt_auth: &Option<AuthBearer>,
    headers: &HeaderMap,
) -> Result<String, Response> {
    if let Some(cred) = try_authenticate_merchant_headers(state, headers)? {
        if let Some(mid) = cred.merchant_id {
            return Ok(mid);
        }
        let m = state
            .db
            .miniapp_get_merchant_by_owner(gpui_telegram_core::types::UserId(
                cred.owner_user_id.max(0) as u64,
            ))
            .map_err(map_miniapp_store_err)?
            .ok_or_else(|| {
                err_resp(
                    StatusCode::FORBIDDEN,
                    "merchant_not_registered",
                    "App owner has no registered merchant account",
                )
            })?;
        return Ok(m.merchant_id);
    }
    if let Some(auth) = opt_auth {
        let m = state
            .db
            .miniapp_get_merchant_by_owner(auth.user_id)
            .map_err(map_miniapp_store_err)?
            .ok_or_else(|| {
                err_resp(
                    StatusCode::FORBIDDEN,
                    "merchant_not_registered",
                    "Caller has no registered merchant account",
                )
            })?;
        return Ok(m.merchant_id);
    }
    Err(err_resp(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Merchant app credentials or merchant owner AuthBearer required",
    ))
}

/// `POST /api/v1/fabushi/apps/payments/refunds` — atomic full or partial refund reversing
/// buyer Stars balance (for Stars orders) and proportional merchant net / platform fee ledger.
async fn payments_refund_order(
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RefundMiniAppOrderRequest>,
) -> Response {
    let merchant_id = match resolve_merchant_id_for_caller(&state, &opt_auth, &headers) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let idem_hdr = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let idempotency_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(idem_hdr);

    let now_ms = chrono::Utc::now().timestamp_millis();
    let (refund_resp, updated_order, is_fresh) = match state
        .db
        .miniapp_refund_order_atomic(RefundOrderInput {
            order_id: req.order_id.trim(),
            merchant_id: &merchant_id,
            amount_minor: req.amount_minor,
            reason: req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            idempotency_key,
            now_ms,
        }) {
        Ok(res) => res,
        Err(e) => return map_miniapp_store_err(e),
    };

    if is_fresh {
        let _ = dispatch_signed_merchant_webhook(
            &state,
            &updated_order,
            "payment.refunded",
            Some(&refund_resp.refund_id),
        )
        .await;
    }

    with_no_store((StatusCode::OK, Json(refund_resp)).into_response())
}

/// Dispatches an SSRF-hardened, HMAC-SHA256 signed webhook event to the merchant's configured
/// `notify_url` / `webhook_url` and records delivery status in `miniapp_webhook_deliveries`.
pub(crate) async fn dispatch_signed_merchant_webhook(
    state: &AppState,
    order: &MiniAppPaymentOrderRecord,
    event_type: &str,
    refund_id: Option<&str>,
) -> Option<MiniAppWebhookDeliveryRecord> {
    let cred = state.db.miniapp_get_app_credentials(&order.app_id).ok().flatten()?;
    let merchant = state.db.miniapp_get_merchant_by_id(&order.merchant_id).ok().flatten();
    let target_url = order
        .notify_url
        .clone()
        .or_else(|| cred.webhook_url.clone())
        .or_else(|| merchant.and_then(|m| m.webhook_url))?;
    let target_url = target_url.trim().to_string();
    if target_url.is_empty() {
        return None;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1000;
    let event_id = format!("evt_mapp_{}", Uuid::new_v4().simple());
    let delivery_id = format!("whd_{}", Uuid::new_v4().simple());
    let event = MerchantPaymentWebhookEvent {
        event_id: event_id.clone(),
        event_type: event_type.to_string(),
        order_id: order.order_id.clone(),
        app_id: order.app_id.clone(),
        merchant_id: order.merchant_id.clone(),
        out_trade_no: order.out_trade_no.clone(),
        buyer_open_id: order.buyer_open_id.clone(),
        status: order.status,
        rail: order.selected_rail,
        currency: order.currency.clone(),
        gross_minor: order.amount_minor,
        platform_fee_minor: order.platform_fee_minor,
        merchant_net_minor: order.merchant_net_minor,
        refund_id: refund_id.map(str::to_string),
        receipt_id: order.receipt_id.clone(),
        occurred_at_ms: now_ms,
    };
    let payload_json = serde_json::to_string(&event).ok()?;

    let mut rec = MiniAppWebhookDeliveryRecord {
        delivery_id: delivery_id.clone(),
        order_id: order.order_id.clone(),
        event_id: event_id.clone(),
        event_type: event_type.to_string(),
        target_url: target_url.clone(),
        payload_json: payload_json.clone(),
        attempt_count: 0,
        last_http_status: None,
        last_error: None,
        status: "pending".to_string(),
        next_retry_at_ms: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    let _ = state.db.miniapp_insert_webhook_delivery(&rec);

    // SSRF re-validation right before outbound connection (defeats DNS rebinding).
    let validated = match crate::security::ssrf::validate_outbound_url(
        &target_url,
        state.config.ssrf_allow_private_nets,
    )
    .await
    {
        Ok(v) if state.config.ssrf_allow_private_nets || v.url.scheme() == "https" => v,
        Ok(_) => {
            let err_msg = "Webhook target URL must use https://".to_string();
            rec.status = "blocked_ssrf".to_string();
            rec.last_error = Some(err_msg.clone());
            let _ = state.db.miniapp_update_webhook_delivery(
                &delivery_id,
                0,
                None,
                Some(&err_msg),
                "blocked_ssrf",
                None,
                now_ms,
            );
            return Some(rec);
        }
        Err(e) => {
            rec.status = "blocked_ssrf".to_string();
            rec.last_error = Some(e.clone());
            let _ = state.db.miniapp_update_webhook_delivery(
                &delivery_id,
                0,
                None,
                Some(&e),
                "blocked_ssrf",
                None,
                now_ms,
            );
            return Some(rec);
        }
    };

    let wh_secret = match decrypt_webhook_secret(
        &state.miniapp_identity_secret,
        &order.app_id,
        &cred.webhook_secret_enc,
    ) {
        Ok(s) => s,
        Err(e) => {
            let msg = e.to_string();
            rec.status = "failed".to_string();
            rec.last_error = Some(msg.clone());
            let _ = state.db.miniapp_update_webhook_delivery(
                &delivery_id,
                1,
                None,
                Some(&msg),
                "failed",
                Some(now_ms + 30_000),
                now_ms,
            );
            return Some(rec);
        }
    };
    let sig = match sign_merchant_webhook(&wh_secret, now_secs, payload_json.as_bytes()) {
        Ok(s) => s,
        Err(e) => {
            let msg = e.to_string();
            rec.status = "failed".to_string();
            rec.last_error = Some(msg.clone());
            let _ = state.db.miniapp_update_webhook_delivery(
                &delivery_id,
                1,
                None,
                Some(&msg),
                "failed",
                Some(now_ms + 30_000),
                now_ms,
            );
            return Some(rec);
        }
    };

    let client = match crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        Duration::from_secs(3),
        Duration::from_secs(6),
    ) {
        Ok(c) => c,
        Err(e) => {
            let msg = e.to_string();
            rec.attempt_count = 1;
            rec.status = "failed".to_string();
            rec.last_error = Some(msg.clone());
            let _ = state.db.miniapp_update_webhook_delivery(
                &delivery_id,
                1,
                None,
                Some(&msg),
                "failed",
                Some(now_ms + 30_000),
                now_ms,
            );
            return Some(rec);
        }
    };

    rec.attempt_count = 1;
    let send_res = client
        .post(validated.url.clone())
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Fabushi-Timestamp", now_secs.to_string())
        .header("X-Fabushi-Signature", sig)
        .header("X-Fabushi-Event-Id", &event_id)
        .header("X-Fabushi-Event-Type", event_type)
        .body(payload_json)
        .send()
        .await;

    let done_ms = chrono::Utc::now().timestamp_millis();
    rec.updated_at_ms = done_ms;
    match send_res {
        Ok(resp) => {
            let code = i64::from(resp.status().as_u16());
            rec.last_http_status = Some(code);
            let _ = crate::security::ssrf::read_response_bytes_bounded(resp, 16 * 1024).await;
            if (200..300).contains(&code) {
                rec.status = "delivered".to_string();
                rec.next_retry_at_ms = None;
            } else {
                rec.status = "failed".to_string();
                rec.last_error = Some(format!("HTTP {code}"));
                rec.next_retry_at_ms = Some(done_ms + 30_000);
            }
        }
        Err(e) => {
            rec.status = "failed".to_string();
            rec.last_error = Some(e.to_string());
            rec.next_retry_at_ms = Some(done_ms + 30_000);
        }
    }

    let _ = state.db.miniapp_update_webhook_delivery(
        &delivery_id,
        rec.attempt_count,
        rec.last_http_status,
        rec.last_error.as_deref(),
        &rec.status,
        rec.next_retry_at_ms,
        done_ms,
    );
    Some(rec)
}

/// `GET /api/v1/fabushi/apps/payments/webhooks/{order_id}` — lists delivery attempts for an order.
async fn payments_webhooks_list(
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
) -> Response {
    let merchant_id = match resolve_merchant_id_for_caller(&state, &opt_auth, &headers) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let order = match state.db.miniapp_get_payment_order(order_id.trim()) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "MiniApp payment order not found",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    if order.merchant_id != merchant_id {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Order does not belong to authenticated merchant",
        );
    }
    match state.db.miniapp_list_webhook_deliveries(&order.order_id) {
        Ok(deliveries) => with_no_store(
            (
                StatusCode::OK,
                Json(json!({
                    "order_id": order.order_id,
                    "deliveries": deliveries,
                })),
            )
                .into_response(),
        ),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// `POST /api/v1/fabushi/apps/payments/webhooks/{order_id}` — manually redelivers a signed
/// webhook notification for the order's current settled/refunded/closed state.
async fn payments_webhooks_redeliver(
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(order_id): Path<String>,
) -> Response {
    let merchant_id = match resolve_merchant_id_for_caller(&state, &opt_auth, &headers) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let order = match state.db.miniapp_get_payment_order(order_id.trim()) {
        Ok(Some(o)) => o,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "order_not_found",
                "MiniApp payment order not found",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };
    if order.merchant_id != merchant_id {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Order does not belong to authenticated merchant",
        );
    }
    let event_type = match order.status {
        MiniAppOrderStatus::Paid => "payment.succeeded",
        MiniAppOrderStatus::Refunded | MiniAppOrderStatus::PartiallyRefunded => "payment.refunded",
        MiniAppOrderStatus::Closed | MiniAppOrderStatus::Expired => "payment.closed",
        _ => {
            return err_resp(
                StatusCode::CONFLICT,
                "order_not_settled",
                "Cannot redeliver webhook for an unsettled order",
            );
        }
    };
    match dispatch_signed_merchant_webhook(&state, &order, event_type, None).await {
        Some(delivery) => with_no_store((StatusCode::OK, Json(delivery)).into_response()),
        None => err_resp(
            StatusCode::BAD_REQUEST,
            "no_webhook_url",
            "No notify_url or webhook_url is configured for this order/app/merchant",
        ),
    }
}

// ---------------------------------------------------------------------------
// Verified Fiat PSP Webhook Fulfillment Hooks (Alipay / WeChat Pay / Stripe)
// ---------------------------------------------------------------------------

fn map_fiat_webhook_invalid_input(msg: &str) -> Response {
    let code = if msg.contains("currency") {
        "currency_mismatch"
    } else if msg.contains("rail") || msg.contains("XTR") {
        "rail_not_allowed"
    } else {
        "amount_mismatch"
    };
    err_resp(StatusCode::BAD_REQUEST, code, msg)
}

/// Handles a cryptographically RSA2-verified Alipay webhook whose `out_trade_no` targets a
/// MiniApp order (`ord_mapp_*`), atomically settling the order & crediting the merchant ledger.
pub(crate) async fn handle_verified_alipay_miniapp_webhook(
    state: &AppState,
    order_id: &str,
    params: &BTreeMap<String, String>,
    body: &[u8],
) -> Response {
    let total_amount = match params
        .get("total_amount")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(a) => a,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_amount",
                "Alipay notification missing total_amount",
            );
        }
    };
    let Some(paid_cents) = parse_alipay_amount_cents(total_amount) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_amount",
            "Malformed Alipay total_amount",
        );
    };

    let trade_status = match params
        .get("trade_status")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(ts) => ts,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_trade_status",
                "Alipay notification missing required trade_status",
            );
        }
    };
    match trade_status {
        "TRADE_SUCCESS" | "TRADE_FINISHED" => {}
        "WAIT_BUYER_PAY" | "TRADE_CLOSED" => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": true, "status": "success" })),
            )
                .into_response();
        }
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_trade_status",
                "Unsupported Alipay trade_status",
            );
        }
    }

    let event_id = params
        .get("notify_id")
        .or_else(|| params.get("trade_no"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{order_id}:{trade_status}"));
    let payload_sha256 = sha256_hex(body);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let trade_no = params.get("trade_no").map(String::as_str);
    let event_currency = params
        .get("currency")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("CNY");

    match state.db.miniapp_record_fiat_webhook_and_settle_order_atomic(
        "alipay",
        &event_id,
        &payload_sha256,
        order_id,
        trade_no,
        MiniAppPaymentRail::Alipay,
        paid_cents,
        Some(event_currency),
        now_ms,
    ) {
        Ok((is_fresh, settled)) => {
            if is_fresh {
                let _ =
                    dispatch_signed_merchant_webhook(state, &settled, "payment.succeeded", None)
                        .await;
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "status": "success",
                    "deduplicated": !is_fresh,
                    "order_id": settled.order_id,
                })),
            )
                .into_response()
        }
        Err(MiniAppStoreError::InvalidInput(m)) => map_fiat_webhook_invalid_input(&m),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// Handles a cryptographically verified & AEAD-decrypted WeChat Pay v3 webhook targeting a
/// MiniApp order (`ord_mapp_*`).
pub(crate) async fn handle_verified_wechat_miniapp_webhook(
    state: &AppState,
    order_id: &str,
    event_id: &str,
    transaction_id: Option<&str>,
    tx_json: &Value,
    body: &[u8],
) -> Response {
    let Some(paid_fen) = tx_json.pointer("/amount/total").and_then(|v| v.as_i64()) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_amount",
            "Decrypted WeChat transaction missing required amount.total",
        );
    };
    let event_currency = tx_json
        .pointer("/amount/currency")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("CNY");
    let dedup_id = if !event_id.is_empty() {
        event_id.to_string()
    } else {
        transaction_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("{order_id}:SUCCESS"))
    };
    let payload_sha256 = sha256_hex(body);
    let now_ms = chrono::Utc::now().timestamp_millis();

    match state.db.miniapp_record_fiat_webhook_and_settle_order_atomic(
        "wechat",
        &dedup_id,
        &payload_sha256,
        order_id,
        transaction_id,
        MiniAppPaymentRail::Wechat,
        paid_fen,
        Some(event_currency),
        now_ms,
    ) {
        Ok((is_fresh, settled)) => {
            if is_fresh {
                let _ =
                    dispatch_signed_merchant_webhook(state, &settled, "payment.succeeded", None)
                        .await;
            }
            (
                StatusCode::OK,
                Json(json!({
                    "code": "SUCCESS",
                    "message": "OK",
                    "deduplicated": !is_fresh,
                    "order_id": settled.order_id,
                })),
            )
                .into_response()
        }
        Err(MiniAppStoreError::InvalidInput(m)) => map_fiat_webhook_invalid_input(&m),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// Handles a cryptographically HMAC-verified Stripe webhook targeting a MiniApp order
/// (`ord_mapp_*`), verifying exact minor amount and currency before atomic settlement.
pub(crate) async fn handle_verified_stripe_miniapp_webhook(
    state: &AppState,
    order_id: &str,
    event_id: &str,
    event_type: &str,
    obj: Option<&Value>,
    payload_sha256: &str,
    now_ms: i64,
) -> Response {
    let paid_cents = obj.and_then(|o| {
        o.get("amount_total")
            .or_else(|| o.get("amount_received"))
            .or_else(|| o.get("amount_paid"))
            .and_then(|v| v.as_i64())
    });
    let Some(paid_cents) = paid_cents else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_amount",
            "Stripe payment event missing amount_total/amount_received/amount_paid",
        );
    };
    let event_currency = obj
        .and_then(|o| o.get("currency"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(event_currency) = event_currency else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_currency",
            "Stripe payment event missing currency",
        );
    };
    let external_id = obj.and_then(|o| o.get("id")).and_then(|v| v.as_str());

    match state.db.miniapp_record_fiat_webhook_and_settle_order_atomic(
        "stripe",
        event_id,
        payload_sha256,
        order_id,
        external_id,
        MiniAppPaymentRail::Stripe,
        paid_cents,
        Some(event_currency),
        now_ms,
    ) {
        Ok((is_fresh, settled)) => {
            if is_fresh {
                let _ =
                    dispatch_signed_merchant_webhook(state, &settled, "payment.succeeded", None)
                        .await;
            }
            (
                StatusCode::OK,
                Json(json!({
                    "received": true,
                    "deduplicated": !is_fresh,
                    "event_id": event_id,
                    "event_type": event_type,
                    "order_id": settled.order_id,
                })),
            )
                .into_response()
        }
        Err(MiniAppStoreError::InvalidInput(m)) => map_fiat_webhook_invalid_input(&m),
        Err(e) => map_miniapp_store_err(e),
    }
}

/// `POST /api/v1/fabushi/apps/{app_id}/entitlement` — evaluates authoritative entitlement for the
/// authenticated user on `app_id` and mints a short-lived ES256 signed offline lease JWT
/// (`typ: "fabushi-entitlement+jwt"`), verifiable offline against `GET /.well-known/jwks.json`.
async fn apps_issue_entitlement(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    maybe_body: Option<Json<MiniAppEntitlementIssueRequest>>,
) -> Response {
    if let Err(resp) = validate_app_id(&app_id) {
        return resp;
    }
    if state.db.get_user(auth.user_id).ok().flatten().is_none() {
        let _ = sync_mem_user_to_db(&state, auth.user_id);
    }

    let req = maybe_body.map(|j| j.0).unwrap_or_default();
    let device_id = req
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_string);

    let versions = state
        .db
        .list_fapp_package_versions_meta(&app_id)
        .unwrap_or_default();
    let latest_meta = versions
        .iter()
        .find(|v| v.status == "published")
        .or_else(|| versions.first());
    let manifest = latest_meta
        .and_then(|m| serde_json::from_str::<FabushiAppManifestV1>(&m.manifest_json).ok());
    let monetization = manifest.as_ref().and_then(|m| m.monetization.as_ref());
    let pricing_model = monetization
        .map(|m| m.pricing_model.as_str().to_string())
        .or_else(|| Some(AppPricingModel::Free.as_str().to_string()));
    let requires_paid_entitlement = monetization.is_some_and(|mon| {
        mon.require_entitlement_for_launch
            || mon.require_entitlement_for_download
            || matches!(
                mon.pricing_model,
                AppPricingModel::OneTime | AppPricingModel::Subscription
            )
    });

    let (resolved_owner, _) = state
        .db
        .miniapp_resolve_app_owner_and_title(&app_id)
        .unwrap_or((None, None));
    let is_owner_or_admin = latest_meta.is_some_and(|m| {
        m.publisher_user_id > 0 && m.publisher_user_id == auth.user_id.0 as i64
    }) || resolved_owner == Some(auth.user_id.0 as i64)
        || crate::routes::hermes::caller_is_admin(&state, auth.user_id);

    let now_secs = chrono::Utc::now().timestamp();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let open_id = derive_miniapp_openid(&state.miniapp_identity_secret, &app_id, auth.user_id.0);

    let active_ent = match state
        .db
        .miniapp_get_active_entitlement(&app_id, auth.user_id, now_ms)
    {
        Ok(ent) => ent,
        Err(e) => return map_miniapp_store_err(e),
    };

    let (kind, plan_id, order_id, subscription_expires_at) = if let Some(ent) = active_ent {
        (
            ent.entitlement_kind,
            ent.plan_id,
            ent.order_id,
            ent.expires_at_ms.map(|ms| ms / 1000),
        )
    } else if is_owner_or_admin {
        (MiniAppEntitlementKind::Owner, None, None, None)
    } else if !requires_paid_entitlement {
        (MiniAppEntitlementKind::Free, None, None, None)
    } else {
        let resp = MiniAppEntitlementResponse {
            app_id,
            entitled: false,
            entitlement_kind: MiniAppEntitlementKind::Free,
            open_id: Some(open_id),
            plan_id: None,
            order_id: None,
            device_id,
            entitlement_token: None,
            issued_at: now_secs,
            expires_at: now_secs,
            subscription_expires_at: None,
            pricing_model,
        };
        return with_no_store((StatusCode::OK, Json(resp)).into_response());
    };

    let lease_secs =
        clamp_entitlement_lease_secs(monetization.and_then(|m| m.entitlement_lease_secs));
    let mut exp = now_secs.saturating_add(lease_secs);
    if let Some(sub_exp) = subscription_expires_at {
        if sub_exp <= now_secs {
            let resp = MiniAppEntitlementResponse {
                app_id,
                entitled: false,
                entitlement_kind: kind,
                open_id: Some(open_id),
                plan_id,
                order_id,
                device_id,
                entitlement_token: None,
                issued_at: now_secs,
                expires_at: now_secs,
                subscription_expires_at: Some(sub_exp),
                pricing_model,
            };
            return with_no_store((StatusCode::OK, Json(resp)).into_response());
        }
        exp = exp.min(sub_exp);
    }

    let claims = MiniAppEntitlementClaims {
        iss: state.config.normalized_public_base_url().to_string(),
        sub: open_id.clone(),
        aud: app_id.clone(),
        jti: format!("ent_{}", &Uuid::new_v4().simple().to_string()[..20]),
        entitlement_kind: kind,
        plan_id: plan_id.clone(),
        order_id: order_id.clone(),
        device_id: device_id.clone(),
        min_version: None,
        max_version: None,
        iat: now_secs,
        exp,
        subscription_expires_at,
    };

    let token = match sign_miniapp_entitlement_token(&state.billing_actor_signer, &claims) {
        Ok(t) => t,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "entitlement_sign_failed",
                &e.to_string(),
            );
        }
    };

    let resp = MiniAppEntitlementResponse {
        app_id,
        entitled: true,
        entitlement_kind: kind,
        open_id: Some(open_id),
        plan_id,
        order_id,
        device_id,
        entitlement_token: Some(token),
        issued_at: now_secs,
        expires_at: exp,
        subscription_expires_at,
        pricing_model,
    };
    with_no_store((StatusCode::OK, Json(resp)).into_response())
}

