use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use fabushi_subscription::catalog::MICROS_PER_USD;
use fabushi_subscription::payments::alipay::{
    alipay_canonical_sign_content, alipay_sign_rsa2, alipay_verify_rsa2, parse_alipay_amount_cents,
    parse_alipay_public_key_pkcs1,
};
use fabushi_subscription::payments::iap::{
    AppleIapPolicy, IapVerificationKey, validate_apple_storekit_policy,
    validate_google_play_policy, verify_apple_storekit2_jws, verify_google_play_purchase,
};
use fabushi_subscription::payments::wechat::{
    WECHAT_API_V3_KEY_LEN, wechat_canonical_request_message, wechat_canonical_sign_message,
    wechat_decrypt_aead_aes_256_gcm, wechat_sign_rsa_sha256, wechat_verify_rsa_sha256,
};
use gpui_telegram_proto::{
    ApiKeyResourceScope, BillingInvoice, BillingPaymentRail, BillingPlanId, CheckoutRequest,
    CheckoutResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::routes::billing::{BillingCaller, env_non_empty, resolve_billing_caller, sha256_hex};
use crate::routes::{err_resp, map_telegram_err};
use crate::server::AppState;

const CHECKOUT_TTL_MS: i64 = 30 * 60 * 1_000;

fn format_micros_decimal_2(micros: i64) -> String {
    let cents = (micros.max(0) + 5_000) / 10_000;
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// Creates a real RSA2-signed Alipay order & pending `'open'` billing invoice.
/// Fails closed with `503 alipay_not_configured` if `ALIPAY_PRIVATE_KEY` is missing or malformed.
pub(crate) async fn create_alipay_checkout(
    state: &AppState,
    caller: &BillingCaller,
    _req: &CheckoutRequest,
    entry_kind: String,
    quote: &fabushi_subscription::fx::CheckoutQuote,
) -> Response {
    let private_key = match env_non_empty("ALIPAY_PRIVATE_KEY") {
        Some(k) => k,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                "Alipay signing key (ALIPAY_PRIVATE_KEY) is not configured",
            );
        }
    };
    let app_id = env_non_empty("ALIPAY_APP_ID").unwrap_or_else(|| "fabushi_billing".to_string());

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_at_ms = now_ms.saturating_add(CHECKOUT_TTL_MS);
    let invoice_id = format!("inv_{}", Uuid::new_v4().simple());
    let order_id = format!("ord_ali_{}", Uuid::new_v4().simple());
    let amount_str = format_micros_decimal_2(quote.total_micros);
    let base_url = state.config.normalized_public_base_url();
    let notify_url = format!("{base_url}/api/v1/billing/webhooks/alipay");
    let return_url = format!("{base_url}/billing/success?order_id={order_id}");
    let poll_url = format!("{base_url}/api/v1/billing/orders/{order_id}");
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let biz_content = json!({
        "out_trade_no": order_id,
        "total_amount": amount_str,
        "subject": format!("Fabushi AI Billing - {entry_kind}"),
        "product_code": "FAST_INSTANT_TRADE_PAY",
    })
    .to_string();

    let mut params = BTreeMap::new();
    params.insert("app_id".to_string(), app_id);
    params.insert("biz_content".to_string(), biz_content);
    params.insert("charset".to_string(), "utf-8".to_string());
    params.insert("format".to_string(), "JSON".to_string());
    params.insert("method".to_string(), "alipay.trade.page.pay".to_string());
    params.insert("notify_url".to_string(), notify_url);
    params.insert("return_url".to_string(), return_url);
    params.insert("sign_type".to_string(), "RSA2".to_string());
    params.insert("timestamp".to_string(), timestamp);
    params.insert("version".to_string(), "1.0".to_string());

    let canonical = alipay_canonical_sign_content(&params);
    let signature = match alipay_sign_rsa2(&canonical, &private_key) {
        Ok(s) => s,
        Err(e) => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                &format!("Alipay private key error: {e}"),
            );
        }
    };
    params.insert("sign".to_string(), signature);

    let order_string: String = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter())
        .finish();
    let checkout_url = format!("https://openapi.alipay.com/gateway.do?{order_string}");

    let invoice = BillingInvoice {
        invoice_id: invoice_id.clone(),
        workspace_id: caller.workspace_id.clone(),
        order_id: Some(order_id.clone()),
        entry_kind,
        rail: BillingPaymentRail::Alipay,
        external_invoice_id: None,
        currency: quote.currency.clone(),
        subtotal_micros: quote.subtotal_micros,
        fee_micros: quote.fee_micros,
        total_micros: quote.total_micros,
        status: "open".to_string(),
        pdf_url: None,
        receipt_url: None,
        due_at_ms: Some(expires_at_ms),
        paid_at_ms: None,
        created_at_ms: now_ms,
        credited_usd_micros: quote.credited_usd_micros,
        duration_days: quote.duration_days,
    };
    if let Err(e) = state.db.billing_create_invoice(&invoice) {
        return map_telegram_err(e);
    }

    (
        StatusCode::OK,
        Json(CheckoutResponse {
            checkout_id: invoice_id.clone(),
            order_id,
            rail: BillingPaymentRail::Alipay,
            status: "open".to_string(),
            currency: quote.currency.clone(),
            subtotal_micros: quote.subtotal_micros,
            fee_micros: quote.fee_micros,
            total_micros: quote.total_micros,
            checkout_url: Some(checkout_url.clone()),
            client_secret: None,
            qr_code_url: Some(checkout_url),
            order_string: Some(order_string),
            expires_at_ms: Some(expires_at_ms),
            invoice_id: Some(invoice_id),
            credited_usd_micros: quote.credited_usd_micros,
            cny_per_usd_fen: quote.cny_per_usd_fen,
            poll_url: Some(poll_url),
        }),
    )
        .into_response()
}

/// `POST /api/v1/billing/webhooks/alipay` — verifies real Alipay RSA2 signature (`ALIPAY_PUBLIC_KEY`),
/// enforces replay guard in `billing_webhook_events`, checks exact amount, and atomically fulfills.
pub async fn alipay_billing_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let public_key = match env_non_empty("ALIPAY_PUBLIC_KEY") {
        Some(k) => k,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "alipay_not_configured",
                "Alipay public key (ALIPAY_PUBLIC_KEY) is not configured",
            );
        }
    };
    if parse_alipay_public_key_pkcs1(&public_key).is_err() {
        return err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "alipay_not_configured",
            "ALIPAY_PUBLIC_KEY is malformed",
        );
    }

    let mut params: BTreeMap<String, String> = BTreeMap::new();
    let body_str = String::from_utf8_lossy(&body);
    let is_json = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().contains("json"))
        || body_str.trim_start().starts_with('{');

    if is_json {
        let map = match serde_json::from_slice::<BTreeMap<String, Value>>(&body) {
            Ok(m) => m,
            Err(_) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    "Invalid JSON Alipay webhook payload",
                );
            }
        };
        for (k, v) in map {
            if !v.is_null() {
                let s = v
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string());
                params.insert(k, s);
            }
        }
    } else {
        for (k, v) in url::form_urlencoded::parse(&body) {
            params.insert(k.into_owned(), v.into_owned());
        }
    }

    if let Some(sign_type) = params
        .get("sign_type")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        && !sign_type.eq_ignore_ascii_case("RSA2")
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "unsupported_sign_type",
            "Only RSA2 sign_type is supported",
        );
    }

    let sign = match params
        .get("sign")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(s) => s.to_string(),
        None => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "missing_signature",
                "Missing Alipay RSA2 signature",
            );
        }
    };
    let canonical = alipay_canonical_sign_content(&params);
    if canonical.is_empty() || alipay_verify_rsa2(&canonical, &sign, &public_key).is_err() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_signature",
            "Alipay RSA2 signature verification failed",
        );
    }

    let out_trade_no = match params
        .get("out_trade_no")
        .or_else(|| params.get("order_id"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_out_trade_no",
                "Alipay notification missing out_trade_no",
            );
        }
    };

    if out_trade_no.starts_with("ord_mapp_") {
        return crate::routes::miniapp_payments::handle_verified_alipay_miniapp_webhook(
            &state,
            &out_trade_no,
            &params,
            &body,
        )
        .await;
    }

    let invoice = match state.db.billing_get_invoice_by_order_id(&out_trade_no) {
        Ok(Some(inv)) => inv,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "invoice_not_found",
                "No billing invoice matches out_trade_no",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if invoice.rail != BillingPaymentRail::Alipay {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "rail_mismatch",
            "Invoice was not issued for Alipay checkout",
        );
    }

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
    let expected_cents = invoice.total_micros.saturating_add(5_000) / 10_000;
    if parse_alipay_amount_cents(total_amount) != Some(expected_cents) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "amount_mismatch",
            "Alipay total_amount does not match invoice total",
        );
    }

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
        .unwrap_or_else(|| format!("{out_trade_no}:{trade_status}"));
    let payload_sha256 = sha256_hex(&body);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let trade_no = params.get("trade_no").map(|s| s.as_str());
    match state.db.billing_record_webhook_and_fulfill_invoice_atomic(
        "alipay",
        &event_id,
        &payload_sha256,
        &invoice.invoice_id,
        trade_no,
        BillingPaymentRail::Alipay,
        now_ms,
    ) {
        Ok((is_fresh, fulfilled)) => {
            if is_fresh {
                crate::routes::billing::broadcast_billing_update(
                    &state,
                    &fulfilled.workspace_id,
                    "alipay_paid",
                    fulfilled.order_id.as_deref(),
                    Some(&fulfilled.invoice_id),
                );
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "status": "success",
                    "deduplicated": !is_fresh,
                    "invoice_id": fulfilled.invoice_id,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

/// Creates a WeChat Pay v3 Native checkout order signed with RSA-SHA256 and persists an `'open'` invoice.
pub(crate) async fn create_wechat_checkout(
    state: &AppState,
    caller: &BillingCaller,
    _req: &CheckoutRequest,
    entry_kind: String,
    quote: &fabushi_subscription::fx::CheckoutQuote,
) -> Response {
    let mch_id = match env_non_empty("WECHAT_MCH_ID") {
        Some(v) => v,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "wechat_not_configured",
                "WeChat Pay merchant id (WECHAT_MCH_ID) is not configured",
            );
        }
    };
    let private_key = match env_non_empty("WECHAT_PRIVATE_KEY") {
        Some(v) => v,
        None => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "wechat_not_configured",
                "WeChat Pay private key (WECHAT_PRIVATE_KEY) is not configured",
            );
        }
    };
    let app_id = env_non_empty("WECHAT_APP_ID").unwrap_or_else(|| "wx_fabushi".to_string());
    let serial_no = env_non_empty("WECHAT_SERIAL_NO").unwrap_or_else(|| "SERIAL01".to_string());

    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1_000;
    let expires_at_ms = now_ms.saturating_add(CHECKOUT_TTL_MS);
    let invoice_id = format!("inv_{}", Uuid::new_v4().simple());
    let order_id = format!("ord_wx_{}", Uuid::new_v4().simple());
    let total_fen = ((quote.total_micros + 5_000) / 10_000).max(1);
    let base_url = state.config.normalized_public_base_url();
    let notify_url = format!("{base_url}/api/v1/billing/webhooks/wechat");
    let poll_url = format!("{base_url}/api/v1/billing/orders/{order_id}");

    let req_body = json!({
        "appid": app_id,
        "mchid": mch_id,
        "description": format!("Fabushi AI Billing - {entry_kind}"),
        "out_trade_no": order_id,
        "notify_url": notify_url,
        "amount": { "total": total_fen, "currency": quote.currency, },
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
    let signature = match wechat_sign_rsa_sha256(&canonical, &private_key) {
        Ok(sig) => sig,
        Err(e) => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "wechat_not_configured",
                &format!("WeChat Pay private key error: {e}"),
            );
        }
    };

    let mut qr_code_url = format!("weixin://wxpay/bizpayurl?pr={order_id}");
    let wechat_api_base = env_non_empty("WECHAT_API_BASE").or_else(|| {
        if crate::routes::billing::env_bool("WECHAT_USE_LIVE_API") {
            Some("https://api.mch.weixin.qq.com".to_string())
        } else {
            None
        }
    });
    if let Some(api_base) = wechat_api_base {
        let auth_header = format!(
            "WECHATPAY2-SHA256-RSA2048 mchid=\"{mch_id}\",nonce_str=\"{nonce}\",signature=\"{signature}\",timestamp=\"{now_secs}\",serial_no=\"{serial_no}\""
        );
        let url = format!(
            "{}/v3/pay/transactions/native",
            api_base.trim_end_matches('/')
        );
        let resp = match crate::security::ssrf::shared_http_client()
            .post(url)
            .header("Authorization", auth_header)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(req_body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_GATEWAY,
                    "wechat_upstream_error",
                    &format!("WeChat Pay native order request failed: {e}"),
                );
            }
        };
        if !resp.status().is_success() {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "wechat_upstream_error",
                "WeChat Pay native transaction creation failed",
            );
        }
        let body_val: Value = resp.json().await.unwrap_or(Value::Null);
        if let Some(code_url) = body_val.get("code_url").and_then(|v| v.as_str()) {
            qr_code_url = code_url.to_string();
        }
    }

    let invoice = BillingInvoice {
        invoice_id: invoice_id.clone(),
        workspace_id: caller.workspace_id.clone(),
        order_id: Some(order_id.clone()),
        entry_kind,
        rail: BillingPaymentRail::Wechat,
        external_invoice_id: None,
        currency: quote.currency.clone(),
        subtotal_micros: quote.subtotal_micros,
        fee_micros: quote.fee_micros,
        total_micros: quote.total_micros,
        status: "open".to_string(),
        pdf_url: None,
        receipt_url: None,
        due_at_ms: Some(expires_at_ms),
        paid_at_ms: None,
        created_at_ms: now_ms,
        credited_usd_micros: quote.credited_usd_micros,
        duration_days: quote.duration_days,
    };
    if let Err(e) = state.db.billing_create_invoice(&invoice) {
        return map_telegram_err(e);
    }

    (
        StatusCode::OK,
        Json(CheckoutResponse {
            checkout_id: invoice_id.clone(),
            order_id,
            rail: BillingPaymentRail::Wechat,
            status: "open".to_string(),
            currency: quote.currency.clone(),
            subtotal_micros: quote.subtotal_micros,
            fee_micros: quote.fee_micros,
            total_micros: quote.total_micros,
            checkout_url: None,
            client_secret: None,
            qr_code_url: Some(qr_code_url),
            order_string: None,
            expires_at_ms: Some(expires_at_ms),
            invoice_id: Some(invoice_id),
            credited_usd_micros: quote.credited_usd_micros,
            cny_per_usd_fen: quote.cny_per_usd_fen,
            poll_url: Some(poll_url),
        }),
    )
        .into_response()
}

const WECHAT_WEBHOOK_TOLERANCE_SECS: i64 = 300;

/// `POST /api/v1/billing/webhooks/wechat` — verifies WeChat Pay v3 timestamp (±300s) and
/// RSA-SHA256 headers, decrypts `AEAD_AES_256_GCM` callback resource, validates trade_state and
/// amount.total, and atomically records replay guard + fulfills invoice in ONE transaction.
pub async fn wechat_billing_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let api_v3_key = match env_non_empty("WECHAT_API_V3_KEY") {
        Some(k) if k.len() == WECHAT_API_V3_KEY_LEN => k,
        _ => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "wechat_not_configured",
                "WeChat Pay v3 key (WECHAT_API_V3_KEY, 32 bytes) is not configured",
            );
        }
    };
    let platform_pub = match env_non_empty("WECHAT_PLATFORM_PUBLIC_KEY") {
        Some(k) if parse_alipay_public_key_pkcs1(&k).is_ok() => k,
        _ => {
            return err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "wechat_not_configured",
                "WeChat Pay platform public key (WECHAT_PLATFORM_PUBLIC_KEY) is not configured",
            );
        }
    };

    let timestamp = headers
        .get("wechatpay-timestamp")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let nonce = headers
        .get("wechatpay-nonce")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let signature = headers
        .get("wechatpay-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (ts, nc, sig) = match (timestamp, nonce, signature) {
        (Some(t), Some(n), Some(s)) => (t, n, s),
        _ => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "missing_signature",
                "Missing Wechatpay-Timestamp, Wechatpay-Nonce, or Wechatpay-Signature header",
            );
        }
    };

    let ts_secs = match ts.parse::<i64>() {
        Ok(v) => v,
        Err(_) => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_timestamp",
                "Malformed Wechatpay-Timestamp header",
            );
        }
    };
    let now_secs = chrono::Utc::now().timestamp();
    if (now_secs - ts_secs).abs() > WECHAT_WEBHOOK_TOLERANCE_SECS {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "timestamp_out_of_tolerance",
            "Wechatpay-Timestamp is outside ±300s replay tolerance window",
        );
    }

    let body_str = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                "WeChat webhook body must be valid UTF-8",
            );
        }
    };
    let canonical = wechat_canonical_sign_message(ts, nc, body_str);
    if wechat_verify_rsa_sha256(&canonical, sig, &platform_pub).is_err() {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_signature",
            "WeChat Pay RSA-SHA256 webhook signature verification failed",
        );
    }

    let envelope: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                "WeChat webhook body must be valid JSON",
            );
        }
    };
    let event_id = envelope
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let res_obj = match envelope.get("resource").and_then(|v| v.as_object()) {
        Some(r) => r,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_resource",
                "WeChat webhook missing encrypted resource object",
            );
        }
    };
    let ciphertext = res_obj
        .get("ciphertext")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let res_nonce = res_obj.get("nonce").and_then(|v| v.as_str()).unwrap_or("");
    let aad = res_obj
        .get("associated_data")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let plaintext = match wechat_decrypt_aead_aes_256_gcm(
        api_v3_key.as_bytes(),
        aad.as_bytes(),
        res_nonce.as_bytes(),
        ciphertext,
    ) {
        Ok(pt) => pt,
        Err(e) => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "decryption_failed",
                &format!("WeChat AEAD_AES_256_GCM decryption failed: {e}"),
            );
        }
    };

    let tx_json: Value = match serde_json::from_slice::<Value>(&plaintext) {
        Ok(v) if v.is_object() => v,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_decrypted_payload",
                "Decrypted WeChat resource is not valid JSON",
            );
        }
    };
    let out_trade_no = match tx_json
        .get("out_trade_no")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(o) => o.to_string(),
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_out_trade_no",
                "Decrypted WeChat transaction missing out_trade_no",
            );
        }
    };
    let transaction_id = tx_json
        .get("transaction_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let trade_state = match tx_json
        .get("trade_state")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => s,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_trade_state",
                "Decrypted WeChat transaction missing required trade_state",
            );
        }
    };

    if trade_state != "SUCCESS" {
        return (
            StatusCode::OK,
            Json(json!({ "code": "SUCCESS", "message": "OK", "trade_state": trade_state })),
        )
            .into_response();
    }

    if out_trade_no.starts_with("ord_mapp_") {
        return crate::routes::miniapp_payments::handle_verified_wechat_miniapp_webhook(
            &state,
            &out_trade_no,
            &event_id,
            transaction_id,
            &tx_json,
            &body,
        )
        .await;
    }

    let invoice = match state.db.billing_get_invoice_by_order_id(&out_trade_no) {
        Ok(Some(inv)) => inv,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "invoice_not_found",
                "No billing invoice matches out_trade_no",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if invoice.rail != BillingPaymentRail::Wechat {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "rail_mismatch",
            "Invoice was not issued for WeChat Pay checkout",
        );
    }
    let Some(paid_fen) = tx_json.pointer("/amount/total").and_then(|v| v.as_i64()) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_amount",
            "Decrypted WeChat transaction missing required amount.total",
        );
    };
    if let Some(wx_cur) = tx_json
        .pointer("/amount/currency")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !wx_cur.eq_ignore_ascii_case(&invoice.currency) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "currency_mismatch",
                "WeChat amount.currency does not match invoice currency",
            );
        }
    }
    let expected_fen = invoice.total_micros.saturating_add(5_000) / 10_000;
    if paid_fen != expected_fen {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "amount_mismatch",
            "WeChat amount.total does not match invoice total",
        );
    }

    let dedup_id = if !event_id.is_empty() {
        event_id
    } else {
        transaction_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("{out_trade_no}:{trade_state}"))
    };
    let payload_sha256 = sha256_hex(&body);
    let now_ms = chrono::Utc::now().timestamp_millis();
    match state.db.billing_record_webhook_and_fulfill_invoice_atomic(
        "wechat",
        &dedup_id,
        &payload_sha256,
        &invoice.invoice_id,
        transaction_id,
        BillingPaymentRail::Wechat,
        now_ms,
    ) {
        Ok((is_fresh, fulfilled)) => {
            if is_fresh {
                crate::routes::billing::broadcast_billing_update(
                    &state,
                    &fulfilled.workspace_id,
                    "wechat_paid",
                    fulfilled.order_id.as_deref(),
                    Some(&fulfilled.invoice_id),
                );
            }
            (
                StatusCode::OK,
                Json(json!({
                    "code": "SUCCESS",
                    "message": "OK",
                    "deduplicated": !is_fresh,
                    "invoice_id": fulfilled.invoice_id,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct IapVerifyBody {
    provider: String,
    #[serde(default)]
    signed_transaction_info: Option<String>,
    #[serde(default)]
    jws: Option<String>,
    #[serde(default)]
    purchase_data: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

enum IapFulfillmentKind {
    Subscription(BillingPlanId, u32),
    Credits(i64),
}

const DEFAULT_IAP_APP_ID: &str = "com.fabushi.app";

/// Strict allowlisted IAP product-ID mapping — fails closed (`None`) on any unrecognized SKU.
fn map_iap_product_id(product_id: &str) -> Option<IapFulfillmentKind> {
    let lower = product_id.trim().to_ascii_lowercase();
    match lower.as_str() {
        "fabushi.credits_100" | "com.fabushi.credits_100" | "com.fabushi.credits.100" => {
            Some(IapFulfillmentKind::Credits(100 * MICROS_PER_USD))
        }
        "fabushi.credits_50" | "com.fabushi.credits_50" | "com.fabushi.credits.50" => {
            Some(IapFulfillmentKind::Credits(50 * MICROS_PER_USD))
        }
        "fabushi.credits_10" | "com.fabushi.credits_10" | "com.fabushi.credits.10" => {
            Some(IapFulfillmentKind::Credits(10 * MICROS_PER_USD))
        }
        "fabushi.go_team" | "com.fabushi.go_team" | "fabushi.go-team" => {
            Some(IapFulfillmentKind::Subscription(BillingPlanId::GoTeam, 2))
        }
        "fabushi.go_plus" | "com.fabushi.go_plus" | "fabushi.go-plus" | "fabushi.pro" => {
            Some(IapFulfillmentKind::Subscription(BillingPlanId::GoPlus, 1))
        }
        "fabushi.go" | "com.fabushi.go" | "fabushi.go_monthly" => {
            Some(IapFulfillmentKind::Subscription(BillingPlanId::Go, 1))
        }
        _ => None,
    }
}

fn select_apple_iap_key(key_raw: &str, jws: &str) -> IapVerificationKey {
    let is_rs256 = jws
        .trim()
        .split('.')
        .next()
        .and_then(|h| {
            base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, h).ok()
        })
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("alg").and_then(|a| a.as_str()).map(str::to_string))
        .is_some_and(|alg| alg == "RS256");

    if is_rs256 {
        IapVerificationKey::Rs256PemOrB64(key_raw.to_string())
    } else {
        IapVerificationKey::Es256SpkiPemOrB64(key_raw.to_string())
    }
}

/// `POST /api/v1/billing/iap/verify` — cryptographically verifies Apple StoreKit 2 JWS or
/// Google Play RSA-SHA256 purchase receipts, enforces bundle/package/sandbox/expiry/SKU policy,
/// and atomically records replay guard + fulfills invoice in ONE SQLite transaction.
pub async fn iap_verify(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<IapVerifyBody>,
) -> Response {
    let caller = match resolve_billing_caller(&headers, &state, ApiKeyResourceScope::Billing) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let provider_lower = body.provider.trim().to_ascii_lowercase();

    let (rail, provider_tag, tx_id, product_id, payload_hash) = match provider_lower.as_str() {
        "apple" | "apple_iap" | "app_store" => {
            let pub_key = match env_non_empty("APPLE_IAP_PUBLIC_KEY") {
                Some(k) => k,
                None => {
                    return err_resp(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "apple_iap_not_configured",
                        "Apple IAP verification key (APPLE_IAP_PUBLIC_KEY) is not configured",
                    );
                }
            };
            let jws = match body
                .signed_transaction_info
                .as_deref()
                .or(body.jws.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(j) => j,
                None => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_signed_transaction",
                        "Apple IAP verification requires signed_transaction_info (or jws)",
                    );
                }
            };
            let key = select_apple_iap_key(&pub_key, jws);
            let tx = match verify_apple_storekit2_jws(jws, &key) {
                Ok(t) => t,
                Err(e) => {
                    return err_resp(
                        StatusCode::UNAUTHORIZED,
                        "invalid_signature",
                        &format!("Apple StoreKit 2 JWS verification failed: {e}"),
                    );
                }
            };
            let expected_bundle = env_non_empty("APPLE_IAP_BUNDLE_ID")
                .unwrap_or_else(|| DEFAULT_IAP_APP_ID.to_string());
            let allow_sandbox = env_non_empty("APPLE_IAP_ALLOW_SANDBOX")
                .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
            if let Err(e) = validate_apple_storekit_policy(
                &tx,
                &AppleIapPolicy {
                    expected_bundle_id: &expected_bundle,
                    allow_sandbox,
                    now_ms,
                },
            ) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "iap_policy_rejected",
                    &e.to_string(),
                );
            }
            let hash = sha256_hex(jws.as_bytes());
            (
                BillingPaymentRail::AppleIap,
                "apple_iap",
                tx.transaction_id,
                tx.product_id,
                hash,
            )
        }
        "google" | "google_play" => {
            let pub_key = match env_non_empty("GOOGLE_PLAY_PUBLIC_KEY") {
                Some(k) => k,
                None => {
                    return err_resp(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "google_play_not_configured",
                        "Google Play public key (GOOGLE_PLAY_PUBLIC_KEY) is not configured",
                    );
                }
            };
            let purchase_data = match body
                .purchase_data
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(p) => p,
                None => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_purchase_data",
                        "Google Play verification requires purchase_data",
                    );
                }
            };
            let signature = match body
                .signature
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => s,
                None => {
                    return err_resp(
                        StatusCode::UNAUTHORIZED,
                        "missing_signature",
                        "Google Play verification requires RSA-SHA256 signature",
                    );
                }
            };
            let purchase = match verify_google_play_purchase(purchase_data, signature, &pub_key) {
                Ok(p) => p,
                Err(e) => {
                    return err_resp(
                        StatusCode::UNAUTHORIZED,
                        "invalid_signature",
                        &format!("Google Play receipt verification failed: {e}"),
                    );
                }
            };
            let expected_pkg = env_non_empty("GOOGLE_PLAY_PACKAGE_NAME")
                .unwrap_or_else(|| DEFAULT_IAP_APP_ID.to_string());
            if let Err(e) = validate_google_play_policy(&purchase, &expected_pkg) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "iap_policy_rejected",
                    &e.to_string(),
                );
            }
            let hash = sha256_hex(purchase_data.as_bytes());
            (
                BillingPaymentRail::GooglePlay,
                "google_play",
                purchase.purchase_token,
                purchase.product_id,
                hash,
            )
        }
        other => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "unsupported_iap_provider",
                &format!("Unsupported IAP provider `{other}`; expected `apple` or `google`"),
            );
        }
    };

    let Some(fulfillment_kind) = map_iap_product_id(&product_id) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "unknown_product_id",
            &format!("Unrecognized IAP product_id `{product_id}`"),
        );
    };

    let (entry_kind, amount_micros, credited_usd_micros) = match fulfillment_kind {
        IapFulfillmentKind::Subscription(plan, seats) => {
            let price = fabushi_subscription::catalog::subscription_price_usd_micros(plan, seats)
                .unwrap_or(10 * MICROS_PER_USD);
            (format!("subscription:{}:{seats}", plan.as_str()), price, None)
        }
        IapFulfillmentKind::Credits(micros) => ("Balance top-up".to_string(), micros, Some(micros)),
    };

    let invoice_id = format!("inv_{}", Uuid::new_v4().simple());
    let invoice = BillingInvoice {
        invoice_id: invoice_id.clone(),
        workspace_id: caller.workspace_id.clone(),
        order_id: Some(format!("iap_{tx_id}")),
        entry_kind,
        rail,
        external_invoice_id: Some(tx_id.clone()),
        currency: "USD".to_string(),
        subtotal_micros: amount_micros,
        fee_micros: 0,
        total_micros: amount_micros,
        status: "open".to_string(),
        pdf_url: None,
        receipt_url: None,
        due_at_ms: None,
        paid_at_ms: None,
        created_at_ms: now_ms,
        credited_usd_micros,
        duration_days: None,
    };

    match state.db.billing_record_iap_and_fulfill_atomic(
        provider_tag,
        &tx_id,
        &payload_hash,
        &invoice,
        now_ms,
    ) {
        Ok((false, _)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "deduplicated": true,
                "provider": provider_tag,
                "transaction_id": tx_id,
                "product_id": product_id,
            })),
        )
            .into_response(),
        Ok((true, Some(fulfilled))) => {
            crate::routes::billing::broadcast_billing_update(
                &state,
                &fulfilled.workspace_id,
                "iap_paid",
                fulfilled.order_id.as_deref(),
                Some(&fulfilled.invoice_id),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "deduplicated": false,
                    "provider": provider_tag,
                    "transaction_id": tx_id,
                    "product_id": product_id,
                    "invoice": fulfilled,
                })),
            )
                .into_response()
        }
        Ok((true, None)) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "iap_fulfillment_error",
            "IAP fulfillment returned no invoice",
        ),
        Err(e) => map_telegram_err(e),
    }
}
