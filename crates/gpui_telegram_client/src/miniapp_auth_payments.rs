#![forbid(unsafe_code)]

//! Typed HTTP client methods for Fabushi MiniApp Login & Dual-Rail Payments:
//! - `/api/v1/fabushi/apps/{app_id}/credentials`
//! - `/api/v1/fabushi/apps/{app_id}/auth/{init-data,code,scopes}`
//! - `/.well-known/fabushi-miniapp-openid`
//! - `/api/v1/fabushi/apps/payments/orders/{order_id}` (`GET`, `/pay`, `/cancel`)
//! - `/api/v1/fabushi/merchants/{register,me,ledger,payouts}`

use crate::client::TelegramClient;
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    AppCredentialsCreateRequest, AppCredentialsResponse, CancelMiniAppOrderRequest,
    MerchantLedgerResponse, MerchantPayoutRequest, MerchantPayoutResponse, MerchantProfileDto,
    MerchantRegisterRequest, MiniAppAuthCodeRequest, MiniAppAuthCodeResponse,
    MiniAppInitDataMintRequest, MiniAppInitDataMintResponse, MiniAppOpenIdConfigurationResponse,
    MiniAppOrderDetailResponse, MiniAppPlatform, MiniAppScopeGrantRequest, MiniAppScopesResponse,
    PayMiniAppOrderRequest, PayMiniAppOrderResponse,
};
use reqwest::Method;

/// Validates a MiniApp `app_id` path segment (blocks empty, traversal, slashes, whitespace, control chars).
pub fn validate_miniapp_app_id(raw: &str) -> Result<&str, HttpClientError> {
    let app_id = raw.trim();
    let chars_ok = app_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if app_id.is_empty()
        || app_id.len() > 128
        || app_id.contains("..")
        || app_id.starts_with('.')
        || app_id.ends_with('.')
        || !chars_ok
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Invalid miniapp app_id '{app_id}': expected safe identifier ([A-Za-z0-9._-], <= 128 bytes)"
            ),
        });
    }
    Ok(app_id)
}

/// Validates a MiniApp payment `order_id` path segment (`ord_mapp_*` or safe `[A-Za-z0-9._-]`).
pub fn validate_miniapp_order_id(raw: &str) -> Result<&str, HttpClientError> {
    let order_id = raw.trim();
    let chars_ok = order_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if order_id.is_empty()
        || order_id.len() > 128
        || order_id.contains("..")
        || order_id.starts_with('.')
        || order_id.ends_with('.')
        || !chars_ok
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Invalid miniapp order_id '{order_id}': expected safe identifier ([A-Za-z0-9._-], <= 128 bytes)"
            ),
        });
    }
    Ok(order_id)
}

impl HttpClient {
    /// Fetches OIDC-style MiniApp discovery metadata via `GET /.well-known/fabushi-miniapp-openid`.
    pub async fn get_miniapp_openid_configuration(
        &self,
    ) -> Result<MiniAppOpenIdConfigurationResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/.well-known/fabushi-miniapp-openid",
            None,
            None::<&()>,
        )
        .await
    }

    /// Creates or rotates developer credentials (`app_secret`, `webhook_secret`) via
    /// `POST /api/v1/fabushi/apps/{app_id}/credentials`.
    pub async fn create_or_rotate_miniapp_credentials(
        &self,
        token: &str,
        app_id: &str,
        req: &AppCredentialsCreateRequest,
    ) -> Result<AppCredentialsResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/credentials",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Reads developer credentials metadata (without secret plaintext) via
    /// `GET /api/v1/fabushi/apps/{app_id}/credentials`.
    pub async fn get_miniapp_credentials(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<AppCredentialsResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/credentials",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Mints fresh signed `initData` + ES256 `id_token` + app-isolated `open_id` via
    /// `POST /api/v1/fabushi/apps/{app_id}/auth/init-data`.
    pub async fn mint_miniapp_init_data(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppInitDataMintRequest,
    ) -> Result<MiniAppInitDataMintResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/auth/init-data",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Mints a short-lived, single-use authorization code (+ optional PKCE S256) via
    /// `POST /api/v1/fabushi/apps/{app_id}/auth/code`.
    pub async fn create_miniapp_auth_code(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppAuthCodeRequest,
    ) -> Result<MiniAppAuthCodeResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/auth/code",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Queries the user's currently granted scopes for `app_id` via
    /// `GET /api/v1/fabushi/apps/{app_id}/auth/scopes`.
    pub async fn get_miniapp_scopes(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<MiniAppScopesResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/auth/scopes",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Grants or revokes explicit user scopes for `app_id` via
    /// `POST /api/v1/fabushi/apps/{app_id}/auth/scopes`.
    pub async fn update_miniapp_scopes(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppScopeGrantRequest,
    ) -> Result<MiniAppScopesResponse, HttpClientError> {
        let app_id = validate_miniapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/auth/scopes",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Fetches the authoritative server order summary (`amount_minor`, `currency`, `merchant_name`,
    /// `app_name`, `allowed_rails`, `buyer_stars_balance`) via
    /// `GET /api/v1/fabushi/apps/payments/orders/{order_id}`.
    pub async fn get_miniapp_payment_order(
        &self,
        token: &str,
        order_id: &str,
        platform: Option<MiniAppPlatform>,
    ) -> Result<MiniAppOrderDetailResponse, HttpClientError> {
        let order_id = validate_miniapp_order_id(order_id)?;
        let encoded_id = percent_encode_rfc3986(order_id);
        let path = match platform {
            Some(p) => format!(
                "/api/v1/fabushi/apps/payments/orders/{encoded_id}?platform={}",
                p.as_str()
            ),
            None => format!("/api/v1/fabushi/apps/payments/orders/{encoded_id}"),
        };
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Executes payment for an authoritative order (Stars atomic debit or Fiat checkout creation)
    /// via `POST /api/v1/fabushi/apps/payments/orders/{order_id}/pay`.
    pub async fn pay_miniapp_order(
        &self,
        token: &str,
        order_id: &str,
        req: &PayMiniAppOrderRequest,
    ) -> Result<PayMiniAppOrderResponse, HttpClientError> {
        let order_id = validate_miniapp_order_id(order_id)?;
        if req.pay_token.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "pay_token cannot be empty".to_string(),
            });
        }
        let path = format!(
            "/api/v1/fabushi/apps/payments/orders/{}/pay",
            percent_encode_rfc3986(order_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Cancels an unpaid MiniApp payment order via
    /// `POST /api/v1/fabushi/apps/payments/orders/{order_id}/cancel`.
    pub async fn cancel_miniapp_order(
        &self,
        token: &str,
        order_id: &str,
        req: &CancelMiniAppOrderRequest,
    ) -> Result<MiniAppOrderDetailResponse, HttpClientError> {
        let order_id = validate_miniapp_order_id(order_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/payments/orders/{}/cancel",
            percent_encode_rfc3986(order_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Registers the authenticated user as a MiniApp merchant via
    /// `POST /api/v1/fabushi/merchants/register`.
    pub async fn register_miniapp_merchant(
        &self,
        token: &str,
        req: &MerchantRegisterRequest,
    ) -> Result<MerchantProfileDto, HttpClientError> {
        if req.merchant_name.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "merchant_name cannot be empty".to_string(),
            });
        }
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/merchants/register",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Fetches the authenticated user's merchant profile & balances via
    /// `GET /api/v1/fabushi/merchants/me`.
    pub async fn get_my_miniapp_merchant(
        &self,
        token: &str,
    ) -> Result<MerchantProfileDto, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/fabushi/merchants/me",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Fetches the authenticated merchant's immutable settlement ledger via
    /// `GET /api/v1/fabushi/merchants/ledger`.
    pub async fn get_miniapp_merchant_ledger(
        &self,
        token: &str,
        limit: Option<u32>,
    ) -> Result<MerchantLedgerResponse, HttpClientError> {
        let path = match limit {
            Some(n) => format!("/api/v1/fabushi/merchants/ledger?limit={}", n.clamp(1, 500)),
            None => "/api/v1/fabushi/merchants/ledger".to_string(),
        };
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Requests a settlement payout from the merchant's available balance via
    /// `POST /api/v1/fabushi/merchants/payouts`.
    pub async fn request_miniapp_merchant_payout(
        &self,
        token: &str,
        req: &MerchantPayoutRequest,
    ) -> Result<MerchantPayoutResponse, HttpClientError> {
        if req.amount_minor <= 0 {
            return Err(HttpClientError::Api {
                status: 400,
                message: "payout amount_minor must be positive".to_string(),
            });
        }
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/merchants/payouts",
            Some(token),
            Some(req),
        )
        .await
    }
}

impl TelegramClient {
    pub async fn get_miniapp_openid_configuration(
        &self,
    ) -> Result<MiniAppOpenIdConfigurationResponse, HttpClientError> {
        self.http_client.get_miniapp_openid_configuration().await
    }

    pub async fn create_or_rotate_miniapp_credentials(
        &self,
        app_id: &str,
        req: &AppCredentialsCreateRequest,
    ) -> Result<AppCredentialsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .create_or_rotate_miniapp_credentials(&token, app_id, req)
            .await
    }

    pub async fn get_miniapp_credentials(
        &self,
        app_id: &str,
    ) -> Result<AppCredentialsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_miniapp_credentials(&token, app_id)
            .await
    }

    pub async fn mint_miniapp_init_data(
        &self,
        app_id: &str,
        req: &MiniAppInitDataMintRequest,
    ) -> Result<MiniAppInitDataMintResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .mint_miniapp_init_data(&token, app_id, req)
            .await
    }

    pub async fn create_miniapp_auth_code(
        &self,
        app_id: &str,
        req: &MiniAppAuthCodeRequest,
    ) -> Result<MiniAppAuthCodeResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .create_miniapp_auth_code(&token, app_id, req)
            .await
    }

    pub async fn get_miniapp_scopes(
        &self,
        app_id: &str,
    ) -> Result<MiniAppScopesResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.get_miniapp_scopes(&token, app_id).await
    }

    pub async fn update_miniapp_scopes(
        &self,
        app_id: &str,
        req: &MiniAppScopeGrantRequest,
    ) -> Result<MiniAppScopesResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .update_miniapp_scopes(&token, app_id, req)
            .await
    }

    pub async fn get_miniapp_payment_order(
        &self,
        order_id: &str,
        platform: Option<MiniAppPlatform>,
    ) -> Result<MiniAppOrderDetailResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_miniapp_payment_order(&token, order_id, platform)
            .await
    }

    pub async fn pay_miniapp_order(
        &self,
        order_id: &str,
        req: &PayMiniAppOrderRequest,
    ) -> Result<PayMiniAppOrderResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .pay_miniapp_order(&token, order_id, req)
            .await
    }

    pub async fn cancel_miniapp_order(
        &self,
        order_id: &str,
        req: &CancelMiniAppOrderRequest,
    ) -> Result<MiniAppOrderDetailResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .cancel_miniapp_order(&token, order_id, req)
            .await
    }

    pub async fn register_miniapp_merchant(
        &self,
        req: &MerchantRegisterRequest,
    ) -> Result<MerchantProfileDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .register_miniapp_merchant(&token, req)
            .await
    }

    pub async fn get_my_miniapp_merchant(&self) -> Result<MerchantProfileDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.get_my_miniapp_merchant(&token).await
    }

    pub async fn get_miniapp_merchant_ledger(
        &self,
        limit: Option<u32>,
    ) -> Result<MerchantLedgerResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_miniapp_merchant_ledger(&token, limit)
            .await
    }

    pub async fn request_miniapp_merchant_payout(
        &self,
        req: &MerchantPayoutRequest,
    ) -> Result<MerchantPayoutResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .request_miniapp_merchant_payout(&token, req)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ClientConfig;
    use axum::extract::Query;
    use axum::http::HeaderMap;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use gpui_telegram_proto::miniapp_auth_payments_contracts::{
        MerchantLedgerEntryDto, MiniAppGoodsType, MiniAppOrderLineItem, MiniAppOrderStatus,
        MiniAppPaymentRail,
    };
    use std::collections::HashMap;

    #[test]
    fn validators_reject_path_traversal_and_malformed_ids() {
        assert_eq!(
            validate_miniapp_app_id("com.fabushi.global-dharma").unwrap(),
            "com.fabushi.global-dharma"
        );
        assert_eq!(
            validate_miniapp_order_id("ord_mapp_20261207_abc").unwrap(),
            "ord_mapp_20261207_abc"
        );
        for bad in ["", "../etc", "a/b", "app id", "a?b=1", ".leading", "trailing."] {
            assert!(validate_miniapp_app_id(bad).is_err(), "app_id={bad}");
            assert!(validate_miniapp_order_id(bad).is_err(), "order_id={bad}");
        }
    }

    #[tokio::test]
    async fn miniapp_auth_payments_and_merchant_http_routes_roundtrip() {
        let router = Router::new()
            .route(
                "/.well-known/fabushi-miniapp-openid",
                get(|| async {
                    Json(MiniAppOpenIdConfigurationResponse {
                        issuer: "https://fabushi.app".to_string(),
                        jwks_uri: "https://fabushi.app/.well-known/jwks.json".to_string(),
                        code2session_endpoint:
                            "https://fabushi.app/api/v1/fabushi/apps/auth/code2session".to_string(),
                        userinfo_endpoint:
                            "https://fabushi.app/api/v1/fabushi/apps/auth/userinfo".to_string(),
                        id_token_signing_alg_values_supported: vec!["ES256".to_string()],
                        scopes_supported: vec!["openid".to_string(), "profile".to_string()],
                        code_challenge_methods_supported: vec!["S256".to_string()],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/com.cloudbrew.coffee/auth/init-data",
                post(
                    |headers: HeaderMap, Json(body): Json<MiniAppInitDataMintRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-user")
                        );
                        assert_eq!(body.platform, Some(MiniAppPlatform::Desktop));
                        Json(MiniAppInitDataMintResponse {
                            init_data: "auth_date=1700000000&hash=abc".to_string(),
                            id_token: "hdr.pay.sig".to_string(),
                            open_id: "fb_oid_12345".to_string(),
                            union_id: Some("fb_uid_999".to_string()),
                            app_id: "com.cloudbrew.coffee".to_string(),
                            auth_date: 1_700_000_000,
                            expires_at: 1_700_000_300,
                            scopes: vec!["openid".to_string(), "profile".to_string()],
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/com.cloudbrew.coffee/auth/code",
                post(
                    |headers: HeaderMap, Json(body): Json<MiniAppAuthCodeRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-user")
                        );
                        assert_eq!(body.code_challenge_method.as_deref(), Some("S256"));
                        Json(MiniAppAuthCodeResponse {
                            code: "fb_code_once".to_string(),
                            expires_in: 120,
                            state: body.state,
                            app_id: "com.cloudbrew.coffee".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/com.cloudbrew.coffee/auth/scopes",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-user")
                    );
                    Json(MiniAppScopesResponse {
                        app_id: "com.cloudbrew.coffee".to_string(),
                        granted_scopes: vec!["openid".to_string()],
                        updated_at_ms: 1000,
                    })
                })
                .post(|Json(body): Json<MiniAppScopeGrantRequest>| async move {
                    Json(MiniAppScopesResponse {
                        app_id: "com.cloudbrew.coffee".to_string(),
                        granted_scopes: body.scopes,
                        updated_at_ms: 2000,
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/payments/orders/ord_mapp_001",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(q.get("platform").map(String::as_str), Some("desktop"));
                    Json(MiniAppOrderDetailResponse {
                        order_id: "ord_mapp_001".to_string(),
                        app_id: "com.cloudbrew.coffee".to_string(),
                        app_name: "CloudBrew Coffee".to_string(),
                        merchant_id: "mch_01".to_string(),
                        merchant_name: "CloudBrew Roasters".to_string(),
                        out_trade_no: "brew-100".to_string(),
                        title: "Oat Latte".to_string(),
                        description: Some("Large iced".to_string()),
                        status: MiniAppOrderStatus::Created,
                        amount_minor: 500,
                        currency: "XTR".to_string(),
                        goods_type: MiniAppGoodsType::Digital,
                        line_items: vec![MiniAppOrderLineItem {
                            sku: Some("latte-lg".to_string()),
                            label: "Oat Latte".to_string(),
                            quantity: 1,
                            unit_amount_minor: 500,
                            total_amount_minor: 500,
                        }],
                        allowed_rails: vec![MiniAppPaymentRail::Stars],
                        selected_rail: None,
                        buyer_stars_balance: Some(1200),
                        refunded_minor: 0,
                        receipt_id: None,
                        is_subscription: false,
                        expires_at_ms: 9_999_999_999_000,
                        paid_at_ms: None,
                        created_at_ms: 1_700_000_000_000,
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/payments/orders/ord_mapp_001/pay",
                post(|Json(body): Json<PayMiniAppOrderRequest>| async move {
                    assert_eq!(body.rail, MiniAppPaymentRail::Stars);
                    Json(PayMiniAppOrderResponse {
                        order_id: "ord_mapp_001".to_string(),
                        status: MiniAppOrderStatus::Paid,
                        rail: MiniAppPaymentRail::Stars,
                        currency: "XTR".to_string(),
                        amount_minor: 500,
                        paid_at_ms: Some(1_700_000_001_000),
                        receipt_id: Some("rcpt_001".to_string()),
                        checkout_url: None,
                        qr_code_url: None,
                        client_secret: None,
                        order_string: None,
                        buyer_stars_balance_after: Some(700),
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/payments/orders/ord_mapp_001/cancel",
                post(|Json(body): Json<CancelMiniAppOrderRequest>| async move {
                    assert_eq!(body.reason.as_deref(), Some("user_cancelled"));
                    Json(MiniAppOrderDetailResponse {
                        order_id: "ord_mapp_001".to_string(),
                        app_id: "com.cloudbrew.coffee".to_string(),
                        app_name: "CloudBrew Coffee".to_string(),
                        merchant_id: "mch_01".to_string(),
                        merchant_name: "CloudBrew Roasters".to_string(),
                        out_trade_no: "brew-100".to_string(),
                        title: "Oat Latte".to_string(),
                        description: None,
                        status: MiniAppOrderStatus::Closed,
                        amount_minor: 500,
                        currency: "XTR".to_string(),
                        goods_type: MiniAppGoodsType::Digital,
                        line_items: Vec::new(),
                        allowed_rails: vec![MiniAppPaymentRail::Stars],
                        selected_rail: None,
                        buyer_stars_balance: Some(1200),
                        refunded_minor: 0,
                        receipt_id: None,
                        is_subscription: false,
                        expires_at_ms: 9_999_999_999_000,
                        paid_at_ms: None,
                        created_at_ms: 1_700_000_000_000,
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/merchants/register",
                post(|Json(body): Json<MerchantRegisterRequest>| async move {
                    Json(MerchantProfileDto {
                        merchant_id: "mch_01".to_string(),
                        owner_user_id: 42,
                        developer_org_id: body
                            .developer_org_id
                            .unwrap_or_else(|| "org_default".to_string()),
                        merchant_name: body.merchant_name,
                        status: "active".to_string(),
                        fee_bps: 300,
                        settlement_currency: body.settlement_currency,
                        available_balance_minor: 0,
                        pending_balance_minor: 0,
                        total_settled_minor: 0,
                        contact_email: body.contact_email,
                        webhook_url: body.webhook_url,
                        created_at_ms: 1000,
                        updated_at_ms: 1000,
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/merchants/me",
                get(|| async {
                    Json(MerchantProfileDto {
                        merchant_id: "mch_01".to_string(),
                        owner_user_id: 42,
                        developer_org_id: "org_coffee".to_string(),
                        merchant_name: "CloudBrew".to_string(),
                        status: "active".to_string(),
                        fee_bps: 300,
                        settlement_currency: "XTR".to_string(),
                        available_balance_minor: 485,
                        pending_balance_minor: 0,
                        total_settled_minor: 485,
                        ..Default::default()
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/merchants/ledger",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(q.get("limit").map(String::as_str), Some("20"));
                    Json(MerchantLedgerResponse {
                        merchant_id: "mch_01".to_string(),
                        available_balance_minor: 485,
                        pending_balance_minor: 0,
                        entries: vec![MerchantLedgerEntryDto {
                            entry_id: "led_1".to_string(),
                            merchant_id: "mch_01".to_string(),
                            order_id: Some("ord_mapp_001".to_string()),
                            entry_type: "sale_net".to_string(),
                            currency: "XTR".to_string(),
                            gross_minor: 500,
                            fee_minor: 15,
                            net_minor: 485,
                            balance_after_minor: 485,
                            description: "Order settlement".to_string(),
                            created_at_ms: 2000,
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/merchants/payouts",
                post(|Json(body): Json<MerchantPayoutRequest>| async move {
                    Json(MerchantPayoutResponse {
                        payout_id: "pay_01".to_string(),
                        merchant_id: "mch_01".to_string(),
                        amount_minor: body.amount_minor,
                        currency: body.currency,
                        status: "submitted".to_string(),
                        destination: body.destination.unwrap_or_default(),
                        balance_after_minor: 85,
                        created_at_ms: 3000,
                    })
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let mut cfg = ClientConfig::default();
        cfg.server_url = format!("http://{addr}");
        let client = TelegramClient::new(cfg);

        // Fail-closed when unauthenticated.
        assert!(
            client
                .get_miniapp_scopes("com.cloudbrew.coffee")
                .await
                .is_err()
        );

        let oidc = client
            .get_miniapp_openid_configuration()
            .await
            .expect("openid config");
        assert_eq!(oidc.issuer, "https://fabushi.app");

        client.set_token(Some("tok-user".to_string()));

        let init = client
            .mint_miniapp_init_data(
                "com.cloudbrew.coffee",
                &MiniAppInitDataMintRequest {
                    platform: Some(MiniAppPlatform::Desktop),
                    ..Default::default()
                },
            )
            .await
            .expect("mint initData");
        assert_eq!(init.open_id, "fb_oid_12345");

        let code = client
            .create_miniapp_auth_code(
                "com.cloudbrew.coffee",
                &MiniAppAuthCodeRequest {
                    code_challenge: Some("abc".to_string()),
                    code_challenge_method: Some("S256".to_string()),
                    state: Some("st-1".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("auth code");
        assert_eq!(code.code, "fb_code_once");
        assert_eq!(code.state.as_deref(), Some("st-1"));

        let scopes = client
            .get_miniapp_scopes("com.cloudbrew.coffee")
            .await
            .expect("get scopes");
        assert_eq!(scopes.granted_scopes, vec!["openid".to_string()]);

        let granted = client
            .update_miniapp_scopes(
                "com.cloudbrew.coffee",
                &MiniAppScopeGrantRequest {
                    scopes: vec!["openid".to_string(), "email".to_string()],
                    revoke: false,
                    reason: Some("receipt".to_string()),
                },
            )
            .await
            .expect("update scopes");
        assert_eq!(granted.granted_scopes.len(), 2);

        let detail = client
            .get_miniapp_payment_order("ord_mapp_001", Some(MiniAppPlatform::Desktop))
            .await
            .expect("get order");
        assert_eq!(detail.amount_minor, 500);
        assert_eq!(detail.buyer_stars_balance, Some(1200));

        let paid = client
            .pay_miniapp_order(
                "ord_mapp_001",
                &PayMiniAppOrderRequest {
                    pay_token: "hdr.pay.sig".to_string(),
                    rail: MiniAppPaymentRail::Stars,
                    platform: MiniAppPlatform::Desktop,
                    idempotency_key: Some("idem-1".to_string()),
                    return_url: None,
                },
            )
            .await
            .expect("pay order");
        assert_eq!(paid.status, MiniAppOrderStatus::Paid);
        assert_eq!(paid.buyer_stars_balance_after, Some(700));

        let cancelled = client
            .cancel_miniapp_order(
                "ord_mapp_001",
                &CancelMiniAppOrderRequest {
                    reason: Some("user_cancelled".to_string()),
                },
            )
            .await
            .expect("cancel order");
        assert_eq!(cancelled.status, MiniAppOrderStatus::Closed);

        let merchant = client
            .register_miniapp_merchant(&MerchantRegisterRequest {
                merchant_name: "CloudBrew".to_string(),
                developer_org_id: Some("org_coffee".to_string()),
                contact_email: Some("ops@cloudbrew.example".to_string()),
                settlement_currency: "XTR".to_string(),
                payout_destination: None,
                webhook_url: None,
            })
            .await
            .expect("register merchant");
        assert_eq!(merchant.merchant_id, "mch_01");

        let me = client.get_my_miniapp_merchant().await.expect("merchant me");
        assert_eq!(me.available_balance_minor, 485);

        let ledger = client
            .get_miniapp_merchant_ledger(Some(20))
            .await
            .expect("merchant ledger");
        assert_eq!(ledger.entries.len(), 1);

        let payout = client
            .request_miniapp_merchant_payout(&MerchantPayoutRequest {
                amount_minor: 400,
                currency: "XTR".to_string(),
                destination: Some("bank_cn_01".to_string()),
                idempotency_key: Some("po-1".to_string()),
            })
            .await
            .expect("merchant payout");
        assert_eq!(payout.balance_after_minor, 85);
    }
}
