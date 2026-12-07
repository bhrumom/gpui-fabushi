use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::payments::stripe::{
    DEFAULT_STRIPE_TOLERANCE_SECS, verify_stripe_signature,
};
use gpui_telegram_proto::{
    ApiKeyResourceScope, BillingInvoice, BillingPaymentRail, BillingPortalResponse,
    CheckoutRequest, CheckoutResponse,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::routes::billing::{BillingCaller, env_non_empty, resolve_billing_caller, sha256_hex};
use crate::routes::{err_resp, map_telegram_err};
use crate::server::AppState;

const CHECKOUT_TTL_MS: i64 = 30 * 60 * 1_000;

/// Creates a Stripe Checkout session (for subscriptions or prepaid credit top-ups) and persists
/// a pending `'open'` `billing_invoices` row that can only be fulfilled by a verified webhook.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_stripe_checkout(
    state: &AppState,
    caller: &BillingCaller,
    req: &CheckoutRequest,
    entry_kind: String,
    currency: String,
    subtotal_micros: i64,
    fee_micros: i64,
    total_micros: i64,
    is_subscription: bool,
) -> Response {
    let secret_key = match env_non_empty("STRIPE_SECRET_KEY") {
        Some(k) => k,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "stripe_not_configured",
                "Stripe API key (STRIPE_SECRET_KEY) is not configured",
            );
        }
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_at_ms = now_ms.saturating_add(CHECKOUT_TTL_MS);
    let invoice_id = format!("inv_{}", Uuid::new_v4().simple());
    let order_id = format!("ord_stripe_{}", Uuid::new_v4().simple());
    let mut checkout_id = format!("cs_{}", Uuid::new_v4().simple());

    let base_url = state.config.normalized_public_base_url();
    let success_url = req
        .success_url
        .clone()
        .unwrap_or_else(|| format!("{base_url}/billing/success?order_id={order_id}"));
    let cancel_url = req
        .cancel_url
        .clone()
        .unwrap_or_else(|| format!("{base_url}/billing/cancel?order_id={order_id}"));

    let invoice = BillingInvoice {
        invoice_id: invoice_id.clone(),
        workspace_id: caller.workspace_id.clone(),
        order_id: Some(order_id.clone()),
        entry_kind: entry_kind.clone(),
        rail: BillingPaymentRail::Stripe,
        external_invoice_id: None,
        currency: currency.clone(),
        subtotal_micros,
        fee_micros,
        total_micros,
        status: "open".to_string(),
        pdf_url: None,
        receipt_url: None,
        due_at_ms: Some(expires_at_ms),
        paid_at_ms: None,
        created_at_ms: now_ms,
    };
    if let Err(e) = state.db.billing_create_invoice(&invoice) {
        return map_telegram_err(e);
    }

    let explicit_api_base = env_non_empty("STRIPE_API_BASE");
    let use_upstream_http = explicit_api_base.is_some() || secret_key.starts_with("sk_live_");
    let mut checkout_url = format!("{base_url}/billing/checkout/{checkout_id}");

    if use_upstream_http {
        let api_base = explicit_api_base
            .unwrap_or_else(|| "https://api.stripe.com".to_string())
            .trim_end_matches('/')
            .to_string();
        let unit_amount_cents = ((total_micros + 5_000) / 10_000).max(50);
        let mode = if is_subscription {
            "subscription"
        } else {
            "payment"
        };
        let mut form: Vec<(String, String)> = vec![
            ("mode".into(), mode.into()),
            ("success_url".into(), success_url),
            ("cancel_url".into(), cancel_url),
            ("client_reference_id".into(), order_id.clone()),
            ("metadata[invoice_id]".into(), invoice_id.clone()),
            ("metadata[order_id]".into(), order_id.clone()),
            ("metadata[workspace_id]".into(), caller.workspace_id.clone()),
            ("payment_method_types[0]".into(), "card".into()),
            ("payment_method_types[1]".into(), "link".into()),
            ("payment_method_types[2]".into(), "alipay".into()),
            ("payment_method_types[3]".into(), "wechat_pay".into()),
            (
                "line_items[0][price_data][currency]".into(),
                currency.to_ascii_lowercase(),
            ),
            (
                "line_items[0][price_data][unit_amount]".into(),
                unit_amount_cents.to_string(),
            ),
            (
                "line_items[0][price_data][product_data][name]".into(),
                entry_kind,
            ),
            ("line_items[0][quantity]".into(), "1".into()),
        ];
        if is_subscription {
            form.push((
                "line_items[0][price_data][recurring][interval]".into(),
                "month".into(),
            ));
        }

        let idem_key = req
            .idempotency_key
            .clone()
            .unwrap_or_else(|| order_id.clone());
        let client = crate::security::ssrf::shared_http_client();
        let resp = match client
            .post(format!("{api_base}/v1/checkout/sessions"))
            .bearer_auth(&secret_key)
            .header("Idempotency-Key", idem_key)
            .form(&form)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_GATEWAY,
                    "stripe_upstream_error",
                    &format!("Stripe checkout request failed: {e}"),
                );
            }
        };
        let status = resp.status();
        let payload: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = payload
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or("Stripe checkout session creation failed");
            return err_resp(StatusCode::BAD_GATEWAY, "stripe_upstream_error", msg);
        }
        if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
            checkout_id = id.to_string();
        }
        if let Some(url) = payload.get("url").and_then(|v| v.as_str()) {
            checkout_url = url.to_string();
        }
    }

    let body = CheckoutResponse {
        checkout_id,
        order_id,
        rail: BillingPaymentRail::Stripe,
        status: "open".to_string(),
        currency,
        subtotal_micros,
        fee_micros,
        total_micros,
        checkout_url: Some(checkout_url),
        client_secret: None,
        qr_code_url: None,
        order_string: None,
        expires_at_ms: Some(expires_at_ms),
    };
    (StatusCode::OK, Json(body)).into_response()
}

/// `POST /api/v1/billing/portal` — generates a customer billing portal redirect URL.
pub async fn billing_portal(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let secret_key = match env_non_empty("STRIPE_SECRET_KEY") {
        Some(k) => k,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "stripe_not_configured",
                "Stripe API key (STRIPE_SECRET_KEY) is not configured",
            );
        }
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_at_ms = now_ms.saturating_add(CHECKOUT_TTL_MS);
    let base_url = state.config.normalized_public_base_url();
    let return_url = format!("{base_url}/billing?workspace_id={}", caller.workspace_id);

    let ws = match state.db.billing_get_workspace(&caller.workspace_id) {
        Ok(w) => w,
        Err(e) => return map_telegram_err(e),
    };
    let explicit_api_base = env_non_empty("STRIPE_API_BASE");
    let use_upstream_http = explicit_api_base.is_some() || secret_key.starts_with("sk_live_");

    if use_upstream_http && let Some(customer_id) = ws.and_then(|w| w.stripe_customer_id) {
        let api_base = explicit_api_base
            .unwrap_or_else(|| "https://api.stripe.com".to_string())
            .trim_end_matches('/')
            .to_string();
        let client = crate::security::ssrf::shared_http_client();
        let resp = match client
            .post(format!("{api_base}/v1/billing_portal/sessions"))
            .bearer_auth(&secret_key)
            .form(&[
                ("customer", customer_id.as_str()),
                ("return_url", return_url.as_str()),
            ])
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_GATEWAY,
                    "stripe_upstream_error",
                    &format!("Stripe portal session request failed: {e}"),
                );
            }
        };
        if !resp.status().is_success() {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "stripe_upstream_error",
                "Stripe billing portal session creation failed",
            );
        }
        let payload: Value = resp.json().await.unwrap_or(Value::Null);
        if let Some(url) = payload.get("url").and_then(|v| v.as_str()) {
            return (
                StatusCode::OK,
                Json(BillingPortalResponse {
                    url: url.to_string(),
                    expires_at_ms: Some(expires_at_ms),
                }),
            )
                .into_response();
        }
    }

    (
        StatusCode::OK,
        Json(BillingPortalResponse {
            url: format!(
                "{base_url}/billing/portal?workspace_id={}",
                caller.workspace_id
            ),
            expires_at_ms: Some(expires_at_ms),
        }),
    )
        .into_response()
}

/// `POST /api/v1/billing/webhooks/stripe` — verifies `Stripe-Signature` HMAC-SHA256 with 300s
/// tolerance, checks `payment_status`, `amount_total`, and `currency`, and atomically records
/// the replay guard + fulfills the invoice in ONE SQLite transaction.
pub async fn stripe_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let webhook_secret = match env_non_empty("STRIPE_WEBHOOK_SECRET") {
        Some(s) => s,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "stripe_not_configured",
                "Stripe webhook secret (STRIPE_WEBHOOK_SECRET) is not configured",
            );
        }
    };

    let sig_header = match headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => s,
        None => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "missing_signature",
                "Missing Stripe-Signature header",
            );
        }
    };

    let now_secs = chrono::Utc::now().timestamp();
    if let Err(err) = verify_stripe_signature(
        sig_header,
        &body,
        &webhook_secret,
        now_secs,
        DEFAULT_STRIPE_TOLERANCE_SECS,
    ) {
        let code = match err {
            SubscriptionError::TimestampOutOfTolerance { .. } => "timestamp_out_of_tolerance",
            _ => "invalid_signature",
        };
        return err_resp(StatusCode::UNAUTHORIZED, code, &err.to_string());
    }

    let event: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                "Stripe webhook body must be a valid JSON object",
            );
        }
    };
    let event_id = match event
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_event_id",
                "Stripe webhook payload missing event `id`",
            );
        }
    };
    let event_type = event
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let payload_sha256 = sha256_hex(&body);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let obj = event.pointer("/data/object");
    let metadata = obj.and_then(|o| o.get("metadata"));
    let invoice_ref = metadata
        .and_then(|m| m.get("invoice_id").or_else(|| m.get("order_id")))
        .and_then(|v| v.as_str())
        .or_else(|| {
            obj.and_then(|o| o.get("client_reference_id"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ws_id = metadata
        .and_then(|m| m.get("workspace_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let (Some(ws), Some(cust)) = (
        ws_id,
        obj.and_then(|o| o.get("customer"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty()),
    ) {
        let _ = state.db.billing_set_stripe_customer_id(ws, cust);
    }

    match event_type.as_str() {
        "checkout.session.completed"
        | "checkout.session.async_payment_succeeded"
        | "payment_intent.succeeded"
        | "invoice.paid"
        | "invoice.payment_succeeded" => {
            // For checkout.session.completed, verify payment_status == "paid" before fulfillment
            // so async/unpaid sessions cannot activate subscriptions or mint credits prematurely.
            if event_type == "checkout.session.completed" {
                let payment_status = obj
                    .and_then(|o| o.get("payment_status"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if !payment_status.eq_ignore_ascii_case("paid") {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "payment_not_paid",
                        "Stripe checkout.session.completed requires payment_status == `paid`",
                    );
                }
            }

            let Some(inv_ref) = invoice_ref else {
                let is_fresh = match state.db.billing_record_webhook_event_once(
                    "stripe",
                    &event_id,
                    &payload_sha256,
                ) {
                    Ok(fresh) => fresh,
                    Err(e) => return map_telegram_err(e),
                };
                return (
                    StatusCode::OK,
                    Json(json!({
                        "received": true,
                        "deduplicated": !is_fresh,
                        "event_id": event_id,
                        "event_type": event_type,
                        "fulfilled_invoice_id": Value::Null,
                    })),
                )
                    .into_response();
            };

            if inv_ref.starts_with("ord_mapp_") {
                return crate::routes::miniapp_payments::handle_verified_stripe_miniapp_webhook(
                    &state,
                    inv_ref,
                    &event_id,
                    &event_type,
                    obj,
                    &payload_sha256,
                    now_ms,
                )
                .await;
            }

            let invoice = match state.db.billing_get_invoice_by_order_id(inv_ref) {
                Ok(Some(inv)) => inv,
                Ok(None) => {
                    return err_resp(
                        StatusCode::NOT_FOUND,
                        "invoice_not_found",
                        "No billing invoice matches Stripe event reference",
                    );
                }
                Err(e) => return map_telegram_err(e),
            };

            // Verify amount_total / amount_received / amount_paid and currency against invoice.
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
            let expected_cents = invoice.total_micros.saturating_add(5_000) / 10_000;
            if paid_cents != expected_cents {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "amount_mismatch",
                    "Stripe event amount does not match invoice total",
                );
            }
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
            if !event_currency.eq_ignore_ascii_case(&invoice.currency) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "currency_mismatch",
                    "Stripe event currency does not match invoice currency",
                );
            }

            let external_id = obj.and_then(|o| o.get("id")).and_then(|v| v.as_str());
            match state.db.billing_record_webhook_and_fulfill_invoice_atomic(
                "stripe",
                &event_id,
                &payload_sha256,
                &invoice.invoice_id,
                external_id,
                BillingPaymentRail::Stripe,
                now_ms,
            ) {
                Ok((is_fresh, fulfilled)) => (
                    StatusCode::OK,
                    Json(json!({
                        "received": true,
                        "deduplicated": !is_fresh,
                        "event_id": event_id,
                        "event_type": event_type,
                        "fulfilled_invoice_id": fulfilled.invoice_id,
                    })),
                )
                    .into_response(),
                Err(e) => map_telegram_err(e),
            }
        }
        "invoice.payment_failed" | "payment_intent.payment_failed" => {
            let is_fresh = match state.db.billing_record_webhook_event_once(
                "stripe",
                &event_id,
                &payload_sha256,
            ) {
                Ok(fresh) => fresh,
                Err(e) => return map_telegram_err(e),
            };
            if is_fresh {
                let is_auto = metadata
                    .and_then(|m| m.get("auto_recharge"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("true"));
                if is_auto && let Some(ws) = ws_id {
                    let reason = obj
                        .and_then(|o| o.pointer("/last_payment_error/message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Stripe automatic recharge payment failed");
                    let _ = state.db.billing_process_auto_recharge_failure(ws, reason);
                }
                if let Some(inv_ref) = invoice_ref {
                    let _ = state.db.billing_mark_invoice_failed(inv_ref);
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "received": true,
                    "deduplicated": !is_fresh,
                    "event_id": event_id,
                    "event_type": event_type,
                    "fulfilled_invoice_id": Value::Null,
                })),
            )
                .into_response()
        }
        "customer.subscription.deleted" => {
            let is_fresh = match state.db.billing_record_webhook_event_once(
                "stripe",
                &event_id,
                &payload_sha256,
            ) {
                Ok(fresh) => fresh,
                Err(e) => return map_telegram_err(e),
            };
            if is_fresh && let Some(ws) = ws_id {
                let _ = state.db.billing_cancel_subscription(ws, true, now_ms);
            }
            (
                StatusCode::OK,
                Json(json!({
                    "received": true,
                    "deduplicated": !is_fresh,
                    "event_id": event_id,
                    "event_type": event_type,
                    "fulfilled_invoice_id": Value::Null,
                })),
            )
                .into_response()
        }
        _ => {
            let is_fresh = match state.db.billing_record_webhook_event_once(
                "stripe",
                &event_id,
                &payload_sha256,
            ) {
                Ok(fresh) => fresh,
                Err(e) => return map_telegram_err(e),
            };
            (
                StatusCode::OK,
                Json(json!({
                    "received": true,
                    "deduplicated": !is_fresh,
                    "event_id": event_id,
                    "event_type": event_type,
                    "fulfilled_invoice_id": Value::Null,
                })),
            )
                .into_response()
        }
    }
}
