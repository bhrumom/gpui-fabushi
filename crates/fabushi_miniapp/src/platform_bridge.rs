//! Platform Identity & Dual-Rail Payment Bridge for Global Fabushi MiniApp.
//!
//! Defines the [`FabushiPlatformBridge`] abstraction so the MiniApp API router can run either:
//! - Mounted directly in-process inside `gpui_telegram_server` (backed directly by `AppState`), or
//! - Standalone in `fabushi_miniapp_server` via [`HttpFabushiPlatformBridge`] speaking to
//!   Fabushi Server's standard `/.well-known/jwks.json`, `/api/v1/fabushi/apps/auth/*`, and
//!   `/api/v1/fabushi/apps/payments/*` endpoints.
//!
//! All verification paths are strictly fail-closed: invalid signatures, expired tokens,
//! mismatched `app_id`, or missing server credentials always return structured errors.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Verifier as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::flagship_fapp::FLAGSHIP_APP_ID;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFabushiIdentity {
    pub openid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unionid: Option<String>,
    pub display_name: String,
    pub username: String,
    #[serde(default)]
    pub avatar_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_user_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSessionExchangeRequest {
    #[serde(default, alias = "initData")]
    pub init_data: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default, alias = "codeVerifier")]
    pub code_verifier: Option<String>,
    #[serde(default, alias = "redirectUri")]
    pub redirect_uri: Option<String>,
    #[serde(default, alias = "legacyWebappInitData")]
    pub legacy_webapp_init_data: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePlatformOrderRequest {
    pub openid: String,
    pub sku_id: String,
    pub title: String,
    pub description: String,
    pub amount_minor: i64,
    pub currency: String,
    pub allowed_rails: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPlatformOrder {
    pub order_id: String,
    pub pay_token: String,
    pub amount_minor: i64,
    pub currency: String,
    pub allowed_rails: Vec<String>,
    pub expires_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformOrderStatus {
    pub order_id: String,
    pub app_id: String,
    pub openid: String,
    pub status: String,
    pub amount_minor: i64,
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_at_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformBridgeError {
    pub status_code: u16,
    pub code: String,
    pub message: String,
}

impl PlatformBridgeError {
    pub fn new(status_code: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status_code,
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn unauthorized(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(401, code, message)
    }

    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(400, code, message)
    }

    pub fn service_unavailable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(503, code, message)
    }

    pub fn internal(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(500, code, message)
    }
}

impl std::fmt::Display for PlatformBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{} {}] {}", self.status_code, self.code, self.message)
    }
}

impl std::error::Error for PlatformBridgeError {}

pub trait FabushiPlatformBridge: Send + Sync {
    fn verify_identity<'a>(
        &'a self,
        req: &'a AuthSessionExchangeRequest,
    ) -> BoxFuture<'a, Result<VerifiedFabushiIdentity, PlatformBridgeError>>;

    fn create_payment_order<'a>(
        &'a self,
        req: &'a CreatePlatformOrderRequest,
    ) -> BoxFuture<'a, Result<CreatedPlatformOrder, PlatformBridgeError>>;

    fn get_payment_order_status<'a>(
        &'a self,
        order_id: &'a str,
    ) -> BoxFuture<'a, Result<PlatformOrderStatus, PlatformBridgeError>>;
}

#[derive(Debug, Clone)]
pub struct HttpFabushiPlatformBridgeConfig {
    pub platform_base_url: String,
    pub app_id: String,
    pub app_secret: Option<String>,
    pub bot_token: Option<String>,
}

impl Default for HttpFabushiPlatformBridgeConfig {
    fn default() -> Self {
        Self {
            platform_base_url: "http://127.0.0.1:8080".to_string(),
            app_id: FLAGSHIP_APP_ID.to_string(),
            app_secret: None,
            bot_token: None,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedJwks {
    fetched_at_unix: i64,
    keys: Vec<JwkEcKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwksDocument {
    #[serde(default)]
    keys: Vec<JwkEcKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwkEcKey {
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    kty: String,
    #[serde(default)]
    crv: String,
    #[serde(default)]
    x: String,
    #[serde(default)]
    y: String,
}

pub struct HttpFabushiPlatformBridge {
    config: HttpFabushiPlatformBridgeConfig,
    http: reqwest::Client,
    jwks_cache: RwLock<Option<CachedJwks>>,
}

impl HttpFabushiPlatformBridge {
    pub fn new(config: HttpFabushiPlatformBridgeConfig) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("init reqwest client for platform bridge: {e}"))?;
        Ok(Self {
            config,
            http,
            jwks_cache: RwLock::new(None),
        })
    }

    fn base_url(&self) -> Result<String, PlatformBridgeError> {
        let trimmed = self.config.platform_base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(PlatformBridgeError::service_unavailable(
                "platform_unconfigured",
                "Fabushi platform server URL is not configured",
            ));
        }
        Ok(trimmed.to_string())
    }

    fn require_app_secret(&self) -> Result<&str, PlatformBridgeError> {
        self.config
            .app_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PlatformBridgeError::service_unavailable(
                    "app_secret_unconfigured",
                    "FABUSHI_GLOBAL_DHARMA_APP_SECRET is not configured on this standalone miniapp server",
                )
            })
    }

    async fn fetch_jwks_keys(&self, force_refresh: bool) -> Result<Vec<JwkEcKey>, PlatformBridgeError> {
        let now = now_unix_secs();
        if !force_refresh {
            if let Ok(guard) = self.jwks_cache.read() {
                if let Some(ref cached) = *guard {
                    if now.saturating_sub(cached.fetched_at_unix) < 300 && !cached.keys.is_empty() {
                        return Ok(cached.keys.clone());
                    }
                }
            }
        }
        let base = self.base_url()?;
        let url = format!("{base}/.well-known/jwks.json");
        let resp = self.http.get(&url).send().await.map_err(|e| {
            PlatformBridgeError::service_unavailable(
                "jwks_fetch_failed",
                format!("Failed to fetch Fabushi JWKS from {url}: {e}"),
            )
        })?;
        if !resp.status().is_success() {
            return Err(PlatformBridgeError::service_unavailable(
                "jwks_http_error",
                format!("Fabushi JWKS endpoint returned HTTP {}", resp.status().as_u16()),
            ));
        }
        let doc: JwksDocument = resp.json().await.map_err(|e| {
            PlatformBridgeError::service_unavailable(
                "jwks_invalid_json",
                format!("Invalid JWKS payload: {e}"),
            )
        })?;
        if doc.keys.is_empty() {
            return Err(PlatformBridgeError::service_unavailable(
                "jwks_empty",
                "Fabushi JWKS returned zero verifying keys",
            ));
        }
        if let Ok(mut guard) = self.jwks_cache.write() {
            *guard = Some(CachedJwks {
                fetched_at_unix: now,
                keys: doc.keys.clone(),
            });
        }
        Ok(doc.keys)
    }

    async fn verify_es256_init_data(
        &self,
        raw_init_data: &str,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let trimmed = raw_init_data.trim();
        if trimmed.is_empty() {
            return Err(PlatformBridgeError::unauthorized(
                "empty_init_data",
                "init_data must not be empty",
            ));
        }

        let (jwt_token, query_user_json) = if trimmed.split('.').count() == 3 && !trimmed.contains('&') {
            (trimmed.to_string(), None)
        } else {
            let params = parse_query_params(trimmed);
            let id_token = params
                .get("id_token")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    PlatformBridgeError::unauthorized(
                        "missing_id_token",
                        "Fabushi init_data does not contain a signed ES256 id_token",
                    )
                })?;
            let user_val = params
                .get("user")
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            (id_token.to_string(), user_val)
        };

        let keys = self.fetch_jwks_keys(false).await?;
        let now = now_unix_secs();
        let claims = match verify_es256_jwt_with_jwks(&jwt_token, &keys, &self.config.app_id, now) {
            Ok(c) => c,
            Err(_) => {
                // Key rotation retry once with fresh JWKS.
                let fresh_keys = self.fetch_jwks_keys(true).await?;
                verify_es256_jwt_with_jwks(&jwt_token, &fresh_keys, &self.config.app_id, now)?
            }
        };

        let openid = claims
            .get("sub")
            .or_else(|| claims.get("openid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PlatformBridgeError::unauthorized(
                    "missing_openid_claim",
                    "Verified id_token missing sub/openid claim",
                )
            })?
            .to_string();

        if let Some(ref u) = query_user_json {
            if let Some(u_oid) = u
                .get("openid")
                .or_else(|| u.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if u_oid != openid {
                    return Err(PlatformBridgeError::unauthorized(
                        "openid_mismatch",
                        "init_data user payload openid does not match signed id_token",
                    ));
                }
            }
        }

        // Security-sensitive cross-app identity (`unionid`) and avatar URL MUST come solely
        // from cryptographically verified ES256 claims, never unverified query parameters.
        let unionid = claims
            .get("unionid")
            .or_else(|| claims.get("union_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let username = claims
            .get("preferred_username")
            .or_else(|| claims.get("username"))
            .or_else(|| query_user_json.as_ref().and_then(|u| u.get("username")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| short_openid_handle(&openid));

        let display_name = claims
            .get("name")
            .or_else(|| claims.get("display_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| query_user_json.as_ref().and_then(extract_display_name))
            .unwrap_or_else(|| username.clone());

        let avatar_url = claims
            .get("picture")
            .or_else(|| claims.get("avatar_url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        Ok(VerifiedFabushiIdentity {
            openid,
            unionid,
            display_name,
            username,
            avatar_url,
            host_user_id: None,
        })
    }

    async fn exchange_pkce_code(
        &self,
        code: &str,
        code_verifier: Option<&str>,
        redirect_uri: Option<&str>,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let base = self.base_url()?;
        let app_secret = self.require_app_secret()?;
        let url = format!("{base}/api/v1/fabushi/apps/auth/code2session");
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "app_id": self.config.app_id,
                "app_secret": app_secret,
                "code": code.trim(),
                "code_verifier": code_verifier,
                "redirect_uri": redirect_uri,
            }))
            .send()
            .await
            .map_err(|e| {
                PlatformBridgeError::service_unavailable(
                    "code2session_network_error",
                    format!("Failed to call code2session: {e}"),
                )
            })?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if !status.is_success() {
            let msg = body
                .get("message")
                .or_else(|| body.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("Fabushi code2session rejected login code");
            return Err(PlatformBridgeError::new(
                status.as_u16(),
                "code2session_failed",
                msg,
            ));
        }

        let openid = body
            .get("openid")
            .or_else(|| body.get("open_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PlatformBridgeError::internal(
                    "code2session_missing_openid",
                    "code2session response missing openid",
                )
            })?
            .to_string();
        let unionid = body
            .get("unionid")
            .or_else(|| body.get("union_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut username = short_openid_handle(&openid);
        let mut display_name = username.clone();
        let mut avatar_url = String::new();

        if let Some(access_token) = body
            .get("access_token")
            .or_else(|| body.get("accessToken"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let info_url = format!("{base}/api/v1/fabushi/apps/auth/userinfo");
            if let Ok(info_resp) = self.http.get(&info_url).bearer_auth(access_token).send().await {
                if info_resp.status().is_success() {
                    if let Ok(info_val) = info_resp.json::<Value>().await {
                        if let Some(u) = info_val
                            .get("username")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            username = u.to_string();
                        }
                        if let Some(d) = info_val
                            .get("display_name")
                            .or_else(|| info_val.get("displayName"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            display_name = d.to_string();
                        } else {
                            display_name = username.clone();
                        }
                        if let Some(av) = info_val
                            .get("avatar_url")
                            .or_else(|| info_val.get("avatarUrl"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                        {
                            avatar_url = av.to_string();
                        }
                    }
                }
            }
        }

        Ok(VerifiedFabushiIdentity {
            openid,
            unionid,
            display_name,
            username,
            avatar_url,
            host_user_id: None,
        })
    }

    fn verify_legacy_webapp_init_data(
        &self,
        raw: &str,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let bot_token = self
            .config
            .bot_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PlatformBridgeError::unauthorized(
                    "legacy_init_data_unconfigured",
                    "Bot token not configured for legacy WebApp initData verification",
                )
            })?;
        let params = verify_legacy_hmac_init_data(bot_token, raw).map_err(|msg| {
            PlatformBridgeError::unauthorized("invalid_legacy_init_data", msg)
        })?;
        let (user_id, username, display_name) = parse_legacy_init_data_user(&params).ok_or_else(|| {
            PlatformBridgeError::unauthorized(
                "missing_legacy_user",
                "Verified legacy initData does not contain a valid user payload",
            )
        })?;
        Ok(VerifiedFabushiIdentity {
            openid: format!("legacy_uid_{user_id}"),
            unionid: None,
            display_name,
            username,
            avatar_url: String::new(),
            host_user_id: Some(user_id),
        })
    }
}

impl FabushiPlatformBridge for HttpFabushiPlatformBridge {
    fn verify_identity<'a>(
        &'a self,
        req: &'a AuthSessionExchangeRequest,
    ) -> BoxFuture<'a, Result<VerifiedFabushiIdentity, PlatformBridgeError>> {
        Box::pin(async move {
            if let Some(code) = req.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return self
                    .exchange_pkce_code(
                        code,
                        req.code_verifier.as_deref(),
                        req.redirect_uri.as_deref(),
                    )
                    .await;
            }
            if let Some(init_data) = req.init_data.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return self.verify_es256_init_data(init_data).await;
            }
            if let Some(legacy) = req
                .legacy_webapp_init_data
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return self.verify_legacy_webapp_init_data(legacy);
            }
            Err(PlatformBridgeError::unauthorized(
                "missing_auth_credentials",
                "Provide Fabushi init_data, PKCE code, or signed legacy_webapp_init_data",
            ))
        })
    }

    fn create_payment_order<'a>(
        &'a self,
        req: &'a CreatePlatformOrderRequest,
    ) -> BoxFuture<'a, Result<CreatedPlatformOrder, PlatformBridgeError>> {
        Box::pin(async move {
            let base = self.base_url()?;
            let app_secret = self.require_app_secret()?;
            let url = format!("{base}/api/v1/fabushi/apps/payments/orders");
            let goods_type = if req.currency.eq_ignore_ascii_case("XTR") {
                "digital"
            } else {
                "service"
            };
            let resp = self
                .http
                .post(&url)
                .header("X-Fabushi-App-Id", &self.config.app_id)
                .header("X-Fabushi-App-Secret", app_secret)
                .header("Idempotency-Key", &req.idempotency_key)
                .json(&json!({
                    "app_id": self.config.app_id,
                    "app_secret": app_secret,
                    "out_trade_no": req.idempotency_key,
                    "title": req.title,
                    "description": req.description,
                    "amount_minor": req.amount_minor,
                    "currency": req.currency,
                    "goods_type": goods_type,
                    "buyer_open_id": req.openid,
                    "line_items": [{
                        "sku": req.sku_id,
                        "label": req.title,
                        "quantity": 1,
                        "unit_amount_minor": req.amount_minor,
                        "total_amount_minor": req.amount_minor,
                    }],
                    "metadata": {
                        "sku_id": req.sku_id,
                        "requested_rails": req.allowed_rails,
                    },
                }))
                .send()
                .await
                .map_err(|e| {
                    PlatformBridgeError::service_unavailable(
                        "payment_order_network_error",
                        format!("Failed to create Fabushi payment order: {e}"),
                    )
                })?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                let msg = body
                    .get("message")
                    .or_else(|| body.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("Platform payment order creation rejected");
                return Err(PlatformBridgeError::new(
                    status.as_u16(),
                    "payment_order_create_failed",
                    msg,
                ));
            }
            let order_id = body
                .get("order_id")
                .or_else(|| body.get("orderId"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    PlatformBridgeError::internal("missing_order_id", "Missing order_id in response")
                })?
                .to_string();
            let pay_token = body
                .get("pay_token")
                .or_else(|| body.get("payToken"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    PlatformBridgeError::internal("missing_pay_token", "Missing pay_token in response")
                })?
                .to_string();
            let expires_at_unix = body
                .get("expires_at_ms")
                .or_else(|| body.get("expiresAtMs"))
                .and_then(Value::as_i64)
                .map(|ms| ms / 1000)
                .or_else(|| body.get("expires_at_unix").and_then(Value::as_i64))
                .unwrap_or_else(|| now_unix_secs() + 900);
            let amount_minor = body
                .get("amount_minor")
                .or_else(|| body.get("amountMinor"))
                .and_then(Value::as_i64)
                .unwrap_or(req.amount_minor);
            let currency = body
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or(&req.currency)
                .to_string();

            Ok(CreatedPlatformOrder {
                order_id,
                pay_token,
                amount_minor,
                currency,
                allowed_rails: req.allowed_rails.clone(),
                expires_at_unix,
            })
        })
    }

    fn get_payment_order_status<'a>(
        &'a self,
        order_id: &'a str,
    ) -> BoxFuture<'a, Result<PlatformOrderStatus, PlatformBridgeError>> {
        Box::pin(async move {
            let base = self.base_url()?;
            let app_secret = self.require_app_secret()?;
            let clean_id = order_id.trim();
            if clean_id.is_empty()
                || !clean_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(PlatformBridgeError::bad_request(
                    "invalid_order_id",
                    "Invalid payment order_id format",
                ));
            }
            let url = format!("{base}/api/v1/fabushi/apps/payments/orders/{clean_id}");
            let resp = self
                .http
                .get(&url)
                .header("X-Fabushi-App-Id", &self.config.app_id)
                .header("X-Fabushi-App-Secret", app_secret)
                .send()
                .await
                .map_err(|e| {
                    PlatformBridgeError::service_unavailable(
                        "payment_status_network_error",
                        format!("Failed to query Fabushi payment order status: {e}"),
                    )
                })?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                let msg = body
                    .get("message")
                    .or_else(|| body.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("Platform order lookup failed");
                return Err(PlatformBridgeError::new(
                    status.as_u16(),
                    "payment_order_status_failed",
                    msg,
                ));
            }
            let app_id = body
                .get("app_id")
                .or_else(|| body.get("appId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let openid = body
                .get("openid")
                .or_else(|| body.get("buyer_open_id"))
                .or_else(|| body.get("buyerOpenId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let order_status = body
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let amount_minor = body
                .get("amount_minor")
                .or_else(|| body.get("amountMinor"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let currency = body
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let rail = body
                .get("selected_rail")
                .or_else(|| body.get("selectedRail"))
                .or_else(|| body.get("rail"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let paid_at_unix = body
                .get("paid_at_ms")
                .or_else(|| body.get("paidAtMs"))
                .and_then(Value::as_i64)
                .map(|ms| ms / 1000)
                .or_else(|| body.get("paid_at_unix").and_then(Value::as_i64));

            Ok(PlatformOrderStatus {
                order_id: clean_id.to_string(),
                app_id,
                openid,
                status: order_status,
                amount_minor,
                currency,
                rail,
                paid_at_unix,
            })
        })
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn short_openid_handle(openid: &str) -> String {
    let suffix: String = openid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if suffix.is_empty() {
        "fabushi_user".to_string()
    } else {
        format!("fb_{suffix}")
    }
}

fn extract_display_name(user: &Value) -> Option<String> {
    if let Some(dn) = user
        .get("display_name")
        .or_else(|| user.get("displayName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(dn.to_string());
    }
    let first = user
        .get("first_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let last = user
        .get("last_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    match (first.is_empty(), last.is_empty()) {
        (false, false) => Some(format!("{first} {last}")),
        (false, true) => Some(first.to_string()),
        (true, false) => Some(last.to_string()),
        (true, true) => None,
    }
}

fn verify_es256_jwt_with_jwks(
    token: &str,
    keys: &[JwkEcKey],
    expected_app_id: &str,
    now_unix: i64,
) -> Result<Value, PlatformBridgeError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(PlatformBridgeError::unauthorized(
            "malformed_jwt",
            "ES256 id_token must have 3 dot-separated segments",
        ));
    }
    let header_bytes = URL_SAFE_NO_PAD.decode(parts[0]).map_err(|_| {
        PlatformBridgeError::unauthorized("invalid_jwt_header", "Failed to decode JWT header")
    })?;
    let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).map_err(|_| {
        PlatformBridgeError::unauthorized("invalid_jwt_payload", "Failed to decode JWT payload")
    })?;
    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|_| {
        PlatformBridgeError::unauthorized("invalid_jwt_sig", "Failed to decode JWT signature")
    })?;

    let header: Value = serde_json::from_slice(&header_bytes).map_err(|_| {
        PlatformBridgeError::unauthorized("invalid_jwt_header_json", "Invalid JWT header JSON")
    })?;
    if header.get("alg").and_then(Value::as_str) != Some("ES256") {
        return Err(PlatformBridgeError::unauthorized(
            "unsupported_jwt_alg",
            "Only ES256 id_tokens are accepted",
        ));
    }
    let want_kid = header.get("kid").and_then(Value::as_str);

    let signature = p256::ecdsa::Signature::from_slice(&sig_bytes)
        .or_else(|_| p256::ecdsa::Signature::from_der(&sig_bytes))
        .map_err(|_| {
            PlatformBridgeError::unauthorized("invalid_es256_signature", "Malformed ES256 signature")
        })?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);

    let mut verified = false;
    for key in keys {
        if key.kty != "EC" || key.crv != "P-256" {
            continue;
        }
        if let (Some(want), Some(have)) = (want_kid, key.kid.as_deref()) {
            if want != have {
                continue;
            }
        }
        let Ok(x) = URL_SAFE_NO_PAD.decode(key.x.trim()) else {
            continue;
        };
        let Ok(y) = URL_SAFE_NO_PAD.decode(key.y.trim()) else {
            continue;
        };
        if x.len() != 32 || y.len() != 32 {
            continue;
        }
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        sec1[1..33].copy_from_slice(&x);
        sec1[33..65].copy_from_slice(&y);
        let Ok(vk) = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1) else {
            continue;
        };
        if vk.verify(signing_input.as_bytes(), &signature).is_ok() {
            verified = true;
            break;
        }
    }

    if !verified {
        return Err(PlatformBridgeError::unauthorized(
            "invalid_jwt_signature",
            "ES256 id_token signature verification failed",
        ));
    }

    let claims: Value = serde_json::from_slice(&payload_bytes).map_err(|_| {
        PlatformBridgeError::unauthorized("invalid_jwt_claims", "Invalid JWT claims JSON")
    })?;

    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| PlatformBridgeError::unauthorized("missing_exp", "id_token missing exp"))?;
    if exp <= now_unix.saturating_sub(30) {
        return Err(PlatformBridgeError::unauthorized(
            "expired_id_token",
            "Fabushi id_token has expired",
        ));
    }

    let aud_matches = match claims.get("aud") {
        Some(Value::String(s)) => s == expected_app_id,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected_app_id)),
        _ => claims.get("app_id").and_then(Value::as_str) == Some(expected_app_id),
    };
    if !aud_matches {
        return Err(PlatformBridgeError::unauthorized(
            "audience_mismatch",
            format!("id_token audience does not match app_id `{expected_app_id}`"),
        ));
    }

    Ok(claims)
}

fn percent_decode_form(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (
                    (bytes[i + 1] as char).to_digit(16),
                    (bytes[i + 2] as char).to_digit(16),
                ) {
                    out.push(((hi << 4) | lo) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_query_params(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw.trim().trim_start_matches('?').split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let dk = percent_decode_form(k);
        if !dk.is_empty() {
            map.insert(dk, percent_decode_form(v));
        }
    }
    map
}

pub(crate) fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_pad = [0u8; BLOCK];
    if key.len() > BLOCK {
        let h = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&h);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut i_key = [0x36u8; BLOCK];
    let mut o_key = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        i_key[i] ^= k_pad[i];
        o_key[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(i_key);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key);
    outer.update(inner_hash);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

pub(crate) fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const LEGACY_INIT_DATA_MAX_AGE_SECS: i64 = 86_400;
const LEGACY_INIT_DATA_MAX_FUTURE_SKEW_SECS: i64 = 300;

pub(crate) fn verify_legacy_hmac_init_data(
    bot_token: &str,
    raw_init_data: &str,
) -> Result<BTreeMap<String, String>, String> {
    verify_legacy_hmac_init_data_at(bot_token, raw_init_data, now_unix_secs())
}

pub(crate) fn verify_legacy_hmac_init_data_at(
    bot_token: &str,
    raw_init_data: &str,
    now_unix: i64,
) -> Result<BTreeMap<String, String>, String> {
    let token = bot_token.trim();
    if token.is_empty() {
        return Err("Bot token is not configured".to_string());
    }
    let mut params = parse_query_params(raw_init_data);
    let provided_hash = params
        .remove("hash")
        .ok_or_else(|| "Missing hash field in initData".to_string())?;
    if provided_hash.len() != 64 || !provided_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid hash format in initData".to_string());
    }
    let auth_date: i64 = params
        .get("auth_date")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&ts| ts > 0)
        .ok_or_else(|| "Missing or invalid auth_date in initData".to_string())?;
    if auth_date > now_unix.saturating_add(LEGACY_INIT_DATA_MAX_FUTURE_SKEW_SECS) {
        return Err("initData auth_date is too far in the future".to_string());
    }
    if now_unix.saturating_sub(auth_date) > LEGACY_INIT_DATA_MAX_AGE_SECS {
        return Err("initData auth_date has expired".to_string());
    }
    let data_check_string = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let secret_key = hmac_sha256(b"WebAppData", token.as_bytes());
    let expected_hex = hex::encode(hmac_sha256(&secret_key, data_check_string.as_bytes()));
    if !ct_eq_bytes(
        expected_hex.as_bytes(),
        provided_hash.to_ascii_lowercase().as_bytes(),
    ) {
        return Err("Invalid initData HMAC signature".to_string());
    }
    Ok(params)
}

pub(crate) fn parse_legacy_init_data_user(
    params: &BTreeMap<String, String>,
) -> Option<(i64, String, String)> {
    let raw_user = params.get("user")?;
    let val: Value = serde_json::from_str(raw_user).ok()?;
    let user_id = val.get("id")?.as_i64()?;
    if user_id <= 0 {
        return None;
    }
    let username = val
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("user_{user_id}"));
    let display_name = extract_display_name(&val).unwrap_or_else(|| username.clone());
    Some((user_id, username, display_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Signer as _;
    use p256::ecdsa::SigningKey;

    fn test_signing_key() -> (SigningKey, JwkEcKey) {
        let secret_bytes = [7u8; 32];
        let sk = SigningKey::from_slice(&secret_bytes).expect("valid test p256 key");
        let vk = sk.verifying_key();
        let encoded = vk.to_encoded_point(false);
        let x = URL_SAFE_NO_PAD.encode(encoded.x().expect("x coord"));
        let y = URL_SAFE_NO_PAD.encode(encoded.y().expect("y coord"));
        let jwk = JwkEcKey {
            kid: Some("kid-test-1".to_string()),
            kty: "EC".to_string(),
            crv: "P-256".to_string(),
            x,
            y,
        };
        (sk, jwk)
    }

    fn sign_test_jwt(sk: &SigningKey, kid: &str, claims: &Value) -> String {
        let hdr = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({ "alg": "ES256", "typ": "JWT", "kid": kid })).unwrap(),
        );
        let pay = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let input = format!("{hdr}.{pay}");
        let sig: p256::ecdsa::Signature = sk.sign(input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        format!("{input}.{sig_b64}")
    }

    #[test]
    fn verifies_valid_es256_jwt_and_rejects_expired_tampered_or_wrong_aud() {
        let (sk, jwk) = test_signing_key();
        let now = 1_800_000_000_i64;
        let valid = sign_test_jwt(
            &sk,
            "kid-test-1",
            &json!({
                "sub": "oid_abc123",
                "aud": FLAGSHIP_APP_ID,
                "name": "慧明",
                "preferred_username": "huiming",
                "exp": now + 300
            }),
        );
        let claims = verify_es256_jwt_with_jwks(&valid, &[jwk.clone()], FLAGSHIP_APP_ID, now)
            .expect("valid ES256 token");
        assert_eq!(claims["sub"], "oid_abc123");

        // Tampered payload rejected
        let tampered = format!("{valid}a");
        assert!(verify_es256_jwt_with_jwks(&tampered, &[jwk.clone()], FLAGSHIP_APP_ID, now).is_err());

        // Expired token rejected
        let expired = sign_test_jwt(
            &sk,
            "kid-test-1",
            &json!({
                "sub": "oid_abc123",
                "aud": FLAGSHIP_APP_ID,
                "exp": now - 120
            }),
        );
        assert!(verify_es256_jwt_with_jwks(&expired, &[jwk.clone()], FLAGSHIP_APP_ID, now).is_err());

        // Wrong audience rejected
        let wrong_aud = sign_test_jwt(
            &sk,
            "kid-test-1",
            &json!({
                "sub": "oid_abc123",
                "aud": "com.other.app",
                "exp": now + 300
            }),
        );
        assert!(verify_es256_jwt_with_jwks(&wrong_aud, &[jwk], FLAGSHIP_APP_ID, now).is_err());
    }

    #[tokio::test]
    async fn http_bridge_fails_closed_when_unconfigured() {
        let bridge = HttpFabushiPlatformBridge::new(HttpFabushiPlatformBridgeConfig {
            platform_base_url: String::new(),
            app_id: FLAGSHIP_APP_ID.to_string(),
            app_secret: None,
            bot_token: None,
        })
        .expect("build bridge");

        let err = bridge
            .verify_identity(&AuthSessionExchangeRequest::default())
            .await
            .expect_err("must reject empty auth request");
        assert_eq!(err.status_code, 401);

        let ord_err = bridge
            .create_payment_order(&CreatePlatformOrderRequest {
                openid: "oid_1".to_string(),
                sku_id: "vip_monthly".to_string(),
                title: "月度会员".to_string(),
                description: "测试".to_string(),
                amount_minor: 2100,
                currency: "CNY".to_string(),
                allowed_rails: vec!["alipay".to_string()],
                idempotency_key: "idem_1".to_string(),
            })
            .await
            .expect_err("must fail closed without base URL / app_secret");
        assert_eq!(ord_err.status_code, 503);
    }

    #[test]
    fn legacy_hmac_init_data_enforces_auth_date_freshness() {
        let bot_token = "bot_secret_test_token";
        let now = 1_800_000_000_i64;
        let sign = |entries: &[(&str, &str)]| -> String {
            let mut map = BTreeMap::new();
            for (k, v) in entries {
                map.insert((*k).to_string(), (*v).to_string());
            }
            let dcs = map
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("\n");
            let secret = hmac_sha256(b"WebAppData", bot_token.as_bytes());
            let hash = hex::encode(hmac_sha256(&secret, dcs.as_bytes()));
            let mut qs: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
            qs.push(format!("hash={hash}"));
            qs.join("&")
        };

        let fresh = sign(&[
            ("auth_date", &now.to_string()),
            ("user", r#"{"id":42,"username":"alice"}"#),
        ]);
        assert!(verify_legacy_hmac_init_data_at(bot_token, &fresh, now).is_ok());

        let stale = sign(&[
            ("auth_date", &(now - LEGACY_INIT_DATA_MAX_AGE_SECS - 10).to_string()),
            ("user", r#"{"id":42,"username":"alice"}"#),
        ]);
        assert!(verify_legacy_hmac_init_data_at(bot_token, &stale, now).is_err());

        let future = sign(&[
            (
                "auth_date",
                &(now + LEGACY_INIT_DATA_MAX_FUTURE_SKEW_SECS + 10).to_string(),
            ),
            ("user", r#"{"id":42,"username":"alice"}"#),
        ]);
        assert!(verify_legacy_hmac_init_data_at(bot_token, &future, now).is_err());

        let missing_date = sign(&[("user", r#"{"id":42,"username":"alice"}"#)]);
        assert!(verify_legacy_hmac_init_data_at(bot_token, &missing_date, now).is_err());
    }
}
