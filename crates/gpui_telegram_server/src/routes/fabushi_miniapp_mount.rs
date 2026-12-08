//! Direct in-process mount of Global Fabushi (`/api/v1/fabushi-miniapp/*`) on
//! `gpui_telegram_server`, backed by [`ServerFabushiPlatformBridge`] implementing
//! [`fabushi_miniapp::platform_bridge::FabushiPlatformBridge`] against the live
//! `AppState` (ES256 `init_data`, PKCE `code` exchange, legacy `@fabushi_bot` HMAC
//! `Telegram.WebApp.initData`, and real Dual-Rail Payment orders).

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use axum::Router;
use fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
use fabushi_miniapp::platform_bridge::{
    AuthSessionExchangeRequest, BoxFuture, CreatePlatformOrderRequest, CreatedPlatformOrder,
    FabushiPlatformBridge, PlatformBridgeError, PlatformOrderStatus, VerifiedFabushiIdentity,
};
use fabushi_miniapp::storage::MiniAppStorage;
use fabushi_miniapp::web_server::{MiniAppServerConfig, build_miniapp_api_router};
use fabushi_subscription::miniapp_auth::{
    DEFAULT_INIT_DATA_MAX_AGE_SECS, DEFAULT_INIT_DATA_MAX_SKEW_SECS, derive_miniapp_openid,
    derive_miniapp_unionid, hash_one_time_secret, verify_init_data_auth_date,
    verify_miniapp_id_token,
};
use fabushi_subscription::miniapp_payments::{
    MiniAppGoodsType, MiniAppOrderStatus, MiniAppPaymentRail, MiniAppPlatform,
    normalize_payment_currency, resolve_allowed_payment_rails,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppOrderLineItem;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::ServerConfig;
use crate::db::miniapp_auth_payments_store::{
    CreatePaymentOrderInput, MiniAppStoreError, OFFICIAL_FABUSHI_MERCHANT_ID,
    OFFICIAL_FABUSHI_ORG_ID,
};
use crate::db::miniapp_store::{
    bytes_to_lower_hex, verify_webapp_init_data, verify_webapp_init_data_with_max_age,
};
use crate::routes::miniapp_auth::resolve_init_data_signing_key;
use crate::routes::miniapp_payments::sign_pay_token_claims_for_order;
use crate::server::{AppState, sync_mem_user_to_db};

const DEFAULT_MINIAPP_ORDER_TTL_SECS: i64 = 1800;
const DEFAULT_FLAGSHIP_BOT_USERNAME: &str = "fabushi_bot";
const DEFAULT_FLAGSHIP_SHORT_NAME: &str = "fabushi";

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn bridge_err(status_code: u16, code: &str, message: impl Into<String>) -> PlatformBridgeError {
    PlatformBridgeError {
        status_code,
        code: code.to_string(),
        message: message.into(),
    }
}

fn is_compact_jws(raw: &str) -> bool {
    if raw.contains('=') || raw.contains('&') || raw.contains(' ') {
        return false;
    }
    let mut parts = raw.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => !a.is_empty() && !b.is_empty() && !c.is_empty(),
        _ => false,
    }
}

fn fallback_display_name(openid: &str) -> String {
    let suffix: String = openid
        .strip_prefix("fb_oid_")
        .unwrap_or(openid)
        .chars()
        .take(8)
        .collect();
    if suffix.is_empty() {
        "Fabushi User".to_string()
    } else {
        format!("Fabushi {suffix}")
    }
}

fn derive_miniapp_session_secret(identity_secret: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi:miniapp:session_secret:v1:");
    hasher.update(identity_secret);
    bytes_to_lower_hex(&hasher.finalize())
}

/// Opens the [`MiniAppStorage`] SQLite database for the mounted Global Fabushi MiniApp routes,
/// honoring `FABUSHI_MINIAPP_DB` in file-backed mode, falling back to
/// `{server_data_dir}/fabushi_miniapp.db`, and strictly using `:memory:` when `config` is
/// in-memory to preserve test isolation.
pub fn open_fabushi_miniapp_storage(config: &ServerConfig) -> Result<MiniAppStorage, String> {
    if config.is_in_memory() {
        return MiniAppStorage::open(Path::new(":memory:"));
    }
    if let Some(env_path) = env_non_empty("FABUSHI_MINIAPP_DB") {
        return MiniAppStorage::open(Path::new(&env_path));
    }
    let db_path = PathBuf::from(config.resolve_db_path());
    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let miniapp_db_path = parent.join("fabushi_miniapp.db");
    MiniAppStorage::open(&miniapp_db_path)
}

/// In-process [`FabushiPlatformBridge`] backed directly by `gpui_telegram_server`'s live
/// [`AppState`] (authoritative ES256 keypair, `miniapp_auth` store, and `miniapp_payments` store).
pub struct ServerFabushiPlatformBridge {
    state: Arc<AppState>,
    app_id: String,
    bot_username: String,
}

impl ServerFabushiPlatformBridge {
    pub fn new(state: Arc<AppState>, app_id: impl Into<String>, bot_username: impl Into<String>) -> Self {
        Self {
            state,
            app_id: app_id.into(),
            bot_username: bot_username.into(),
        }
    }

    fn resolve_org_id(&self) -> String {
        self.state
            .db
            .miniapp_get_app_credentials(&self.app_id)
            .ok()
            .flatten()
            .map(|c| c.developer_org_id)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| OFFICIAL_FABUSHI_ORG_ID.to_string())
    }

    fn build_identity_for_host_user(
        &self,
        user_id: UserId,
        openid: String,
        unionid: Option<String>,
        fallback_user_json: Option<&Value>,
    ) -> VerifiedFabushiIdentity {
        let mut contact = self
            .state
            .db
            .miniapp_get_user_contact_row(user_id)
            .ok()
            .flatten();
        if contact.is_none() {
            let _ = sync_mem_user_to_db(&self.state, user_id);
            contact = self
                .state
                .db
                .miniapp_get_user_contact_row(user_id)
                .ok()
                .flatten();
        }

        let (mut display_name, mut username, avatar_url) = if let Some(c) = contact {
            let full_name = match c
                .last_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(last) if !c.first_name.trim().is_empty() => {
                    format!("{} {last}", c.first_name.trim())
                }
                Some(last) => last.to_string(),
                None => c.first_name.trim().to_string(),
            };
            let avatar = c
                .profile_photo_file_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|fid| {
                    format!(
                        "{}/api/v1/media/{fid}",
                        self.state.config.normalized_public_base_url()
                    )
                })
                .unwrap_or_default();
            (full_name, c.username.unwrap_or_default(), avatar)
        } else {
            (String::new(), String::new(), String::new())
        };

        if let Some(u) = fallback_user_json {
            if display_name.is_empty() {
                let first = u
                    .get("first_name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let last = u
                    .get("last_name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                display_name = match (first.is_empty(), last.is_empty()) {
                    (false, false) => format!("{first} {last}"),
                    (false, true) => first.to_string(),
                    (true, false) => last.to_string(),
                    (true, true) => String::new(),
                };
            }
            if username.is_empty() {
                username = u
                    .get("username")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
            }
        }

        if display_name.is_empty() {
            display_name = if !username.is_empty() {
                username.clone()
            } else {
                fallback_display_name(&openid)
            };
        }

        VerifiedFabushiIdentity {
            openid,
            unionid,
            display_name,
            username,
            avatar_url,
            host_user_id: Some(user_id.0 as i64),
        }
    }

    fn verify_pkce_code(
        &self,
        raw_code: &str,
        code_verifier: Option<&str>,
        redirect_uri: Option<&str>,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let code_hash = hash_one_time_secret(raw_code);
        let consumed = self
            .state
            .db
            .miniapp_consume_auth_code_atomic(
                &self.app_id,
                &code_hash,
                code_verifier,
                redirect_uri,
                now_ms,
            )
            .map_err(|err| match err {
                MiniAppStoreError::AlreadyUsed(m) => bridge_err(401, "code_already_used", m),
                MiniAppStoreError::Expired(m) => bridge_err(401, "code_expired", m),
                MiniAppStoreError::NotFound(m) => bridge_err(401, "invalid_grant", m),
                MiniAppStoreError::Forbidden(m) => bridge_err(403, "invalid_grant", m),
                MiniAppStoreError::InvalidInput(m) => bridge_err(400, "invalid_grant", m),
                MiniAppStoreError::Database(m) => bridge_err(500, "database_error", m),
                other => bridge_err(401, "invalid_grant", other.to_string()),
            })?;

        let openid = derive_miniapp_openid(
            &self.state.miniapp_identity_secret,
            &self.app_id,
            consumed.user_id.0,
        );
        let org_id = self.resolve_org_id();
        let unionid = Some(derive_miniapp_unionid(
            &self.state.miniapp_identity_secret,
            &org_id,
            consumed.user_id.0,
        ));
        Ok(self.build_identity_for_host_user(consumed.user_id, openid, unionid, None))
    }

    fn verify_es256_init_data(
        &self,
        raw_init_data: &str,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let now_secs = chrono::Utc::now().timestamp();
        let expected_iss = self.state.config.normalized_public_base_url();
        let jwks = self.state.billing_actor_signer.jwks();

        if is_compact_jws(raw_init_data) {
            let claims =
                verify_miniapp_id_token(&jwks, raw_init_data, expected_iss, &self.app_id, now_secs)
                    .map_err(|e| {
                        bridge_err(401, "invalid_id_token", format!("ES256 id_token rejected: {e}"))
                    })?;
            verify_init_data_auth_date(
                claims.auth_date,
                now_secs,
                DEFAULT_INIT_DATA_MAX_AGE_SECS,
                DEFAULT_INIT_DATA_MAX_SKEW_SECS,
            )
            .map_err(|e| {
                bridge_err(
                    401,
                    "expired_init_data",
                    format!("init_data auth_date freshness check failed: {e}"),
                )
            })?;
            let display_name = fallback_display_name(&claims.sub);
            return Ok(VerifiedFabushiIdentity {
                openid: claims.sub,
                unionid: claims.unionid,
                display_name,
                username: String::new(),
                avatar_url: String::new(),
                host_user_id: None,
            });
        }

        let cred = self
            .state
            .db
            .miniapp_get_app_credentials(&self.app_id)
            .map_err(|e| bridge_err(500, "database_error", e.to_string()))?;
        let signing_key = resolve_init_data_signing_key(&self.state, &self.app_id, cred.as_ref());
        let params = verify_webapp_init_data(&signing_key, raw_init_data).map_err(|e| {
            bridge_err(
                401,
                "invalid_init_data",
                format!("init_data HMAC verification failed: {e}"),
            )
        })?;

        if let Some(app_id_param) = params.get("app_id") {
            if app_id_param.trim() != self.app_id {
                return Err(bridge_err(
                    401,
                    "app_id_mismatch",
                    "init_data app_id does not match com.fabushi.global-dharma",
                ));
            }
        }

        let id_token = params
            .get("id_token")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                bridge_err(
                    401,
                    "missing_id_token",
                    "init_data is missing ES256 id_token",
                )
            })?;

        let claims = verify_miniapp_id_token(&jwks, id_token, expected_iss, &self.app_id, now_secs)
            .map_err(|e| {
                bridge_err(401, "invalid_id_token", format!("ES256 id_token rejected: {e}"))
            })?;

        if let Some(auth_date_str) = params.get("auth_date") {
            let parsed_auth_date = auth_date_str.trim().parse::<i64>().map_err(|_| {
                bridge_err(401, "invalid_init_data", "init_data auth_date is invalid")
            })?;
            if parsed_auth_date != claims.auth_date {
                return Err(bridge_err(
                    401,
                    "invalid_init_data",
                    "init_data auth_date does not match signed id_token",
                ));
            }
        }
        verify_init_data_auth_date(
            claims.auth_date,
            now_secs,
            DEFAULT_INIT_DATA_MAX_AGE_SECS,
            DEFAULT_INIT_DATA_MAX_SKEW_SECS,
        )
        .map_err(|e| {
            bridge_err(
                401,
                "expired_init_data",
                format!("init_data auth_date freshness check failed: {e}"),
            )
        })?;

        let mut display_name = String::new();
        let mut username = String::new();
        if let Some(user_raw) = params.get("user") {
            let user_val: Value = serde_json::from_str(user_raw).map_err(|_| {
                bridge_err(401, "invalid_init_data", "init_data user JSON is malformed")
            })?;
            if let Some(user_oid) = user_val
                .get("openid")
                .or_else(|| user_val.get("id"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if user_oid != claims.sub {
                    return Err(bridge_err(
                        401,
                        "invalid_init_data",
                        "init_data user openid does not match signed id_token subject",
                    ));
                }
            }
            let first = user_val
                .get("first_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let last = user_val
                .get("last_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            display_name = match (first.is_empty(), last.is_empty()) {
                (false, false) => format!("{first} {last}"),
                (false, true) => first.to_string(),
                (true, false) => last.to_string(),
                (true, true) => String::new(),
            };
            username = user_val
                .get("username")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
        }
        if display_name.is_empty() {
            display_name = if !username.is_empty() {
                username.clone()
            } else {
                fallback_display_name(&claims.sub)
            };
        }

        Ok(VerifiedFabushiIdentity {
            openid: claims.sub,
            unionid: claims.unionid,
            display_name,
            username,
            avatar_url: String::new(),
            host_user_id: None,
        })
    }

    fn verify_legacy_webapp_init_data(
        &self,
        raw_legacy: &str,
    ) -> Result<VerifiedFabushiIdentity, PlatformBridgeError> {
        let bot_token = self
            .state
            .db
            .get_bot_by_username(&self.bot_username)
            .ok()
            .flatten()
            .map(|b| b.bot_token)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| env_non_empty("FABUSHI_BOT_TOKEN"))
            .ok_or_else(|| {
                bridge_err(
                    401,
                    "bot_not_configured",
                    "Companion bot token is not registered for legacy WebApp initData verification",
                )
            })?;

        let params = verify_webapp_init_data_with_max_age(
            &bot_token,
            raw_legacy,
            DEFAULT_INIT_DATA_MAX_AGE_SECS,
        )
        .map_err(|e| {
            bridge_err(
                401,
                "invalid_legacy_init_data",
                format!("Legacy WebApp initData verification failed: {e}"),
            )
        })?;

        let user_raw = params.get("user").ok_or_else(|| {
            bridge_err(
                401,
                "invalid_legacy_init_data",
                "Legacy WebApp initData is missing user payload",
            )
        })?;
        let user_val: Value = serde_json::from_str(user_raw).map_err(|_| {
            bridge_err(
                401,
                "invalid_legacy_init_data",
                "Legacy WebApp initData user JSON is malformed",
            )
        })?;
        let raw_uid = user_val
            .get("id")
            .and_then(|v| v.as_u64())
            .filter(|&id| id > 0)
            .ok_or_else(|| {
                bridge_err(
                    401,
                    "invalid_legacy_init_data",
                    "Legacy WebApp initData missing positive numeric user id",
                )
            })?;

        let openid =
            derive_miniapp_openid(&self.state.miniapp_identity_secret, &self.app_id, raw_uid);
        let org_id = self.resolve_org_id();
        let unionid = Some(derive_miniapp_unionid(
            &self.state.miniapp_identity_secret,
            &org_id,
            raw_uid,
        ));
        Ok(self.build_identity_for_host_user(UserId(raw_uid), openid, unionid, Some(&user_val)))
    }
}

impl FabushiPlatformBridge for ServerFabushiPlatformBridge {
    fn verify_identity<'a>(
        &'a self,
        req: &'a AuthSessionExchangeRequest,
    ) -> BoxFuture<'a, Result<VerifiedFabushiIdentity, PlatformBridgeError>> {
        Box::pin(async move {
            if let Some(code) = req
                .code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return self.verify_pkce_code(
                    code,
                    req.code_verifier.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    req.redirect_uri.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                );
            }

            if let Some(init_data) = req
                .init_data
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if is_compact_jws(init_data) || init_data.contains("id_token=") {
                    return self.verify_es256_init_data(init_data);
                }
                return self.verify_legacy_webapp_init_data(init_data);
            }

            if let Some(legacy) = req
                .legacy_webapp_init_data
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return self.verify_legacy_webapp_init_data(legacy);
            }

            Err(bridge_err(
                401,
                "missing_credentials",
                "Fabushi init_data, PKCE authorization code, or legacy WebApp initData is required",
            ))
        })
    }

    fn create_payment_order<'a>(
        &'a self,
        req: &'a CreatePlatformOrderRequest,
    ) -> BoxFuture<'a, Result<CreatedPlatformOrder, PlatformBridgeError>> {
        Box::pin(async move {
            let openid = req.openid.trim();
            if openid.is_empty() {
                return Err(bridge_err(
                    400,
                    "invalid_openid",
                    "Buyer openid is required to create a payment order",
                ));
            }
            let title = req.title.trim();
            if title.is_empty() || title.len() > 200 {
                return Err(bridge_err(
                    400,
                    "invalid_title",
                    "Order title must be 1..=200 characters",
                ));
            }
            if req.amount_minor <= 0 {
                return Err(bridge_err(
                    400,
                    "invalid_amount",
                    "amount_minor must be strictly positive",
                ));
            }
            let currency = normalize_payment_currency(&req.currency)
                .map_err(|e| bridge_err(400, "invalid_currency", e.to_string()))?;

            let goods_type = MiniAppGoodsType::Digital;
            let platform_rails =
                resolve_allowed_payment_rails(MiniAppPlatform::Desktop, goods_type, &currency)
                    .map_err(|e| bridge_err(400, "invalid_currency", e.to_string()))?;
            let effective_rails: Vec<MiniAppPaymentRail> = if req.allowed_rails.is_empty() {
                platform_rails
            } else {
                let mut filtered = Vec::new();
                for raw_rail in &req.allowed_rails {
                    if let Ok(parsed) = MiniAppPaymentRail::from_str(raw_rail) {
                        if platform_rails.contains(&parsed) && !filtered.contains(&parsed) {
                            filtered.push(parsed);
                        }
                    }
                }
                if filtered.is_empty() {
                    return Err(bridge_err(
                        400,
                        "compliance_blocked",
                        "No requested payment rails are compliant for this currency and goods type",
                    ));
                }
                filtered
            };
            let allowed_rails: Vec<String> = effective_rails
                .iter()
                .map(|r| r.as_str().to_string())
                .collect();

            let cred = self
                .state
                .db
                .miniapp_get_app_credentials(&self.app_id)
                .map_err(|e| bridge_err(500, "database_error", e.to_string()))?;
            let merchant_id = cred
                .as_ref()
                .and_then(|c| c.merchant_id.as_deref())
                .unwrap_or(OFFICIAL_FABUSHI_MERCHANT_ID);
            let merchant = self
                .state
                .db
                .miniapp_get_merchant_by_id(merchant_id)
                .map_err(|e| bridge_err(500, "database_error", e.to_string()))?
                .ok_or_else(|| {
                    bridge_err(
                        503,
                        "merchant_not_ready",
                        "Official flagship merchant is not provisioned",
                    )
                })?;
            if merchant.status != "active" {
                return Err(bridge_err(
                    503,
                    "merchant_not_ready",
                    "Official flagship merchant is not active",
                ));
            }

            let scoped_idem: Option<String> = Some(req.idempotency_key.trim())
                .filter(|s| !s.is_empty())
                .map(|k| format!("oid_{}", hash_one_time_secret(&format!("{openid}\0{k}"))));
            let out_trade_no = match scoped_idem.as_deref() {
                Some(scoped) => format!("dharma_{scoped}"),
                None => format!("dharma_{}", Uuid::new_v4().simple()),
            };

            let sku_trimmed = req.sku_id.trim();
            let line_items = vec![MiniAppOrderLineItem {
                sku: (!sku_trimmed.is_empty()).then(|| sku_trimmed.to_string()),
                label: title.to_string(),
                quantity: 1,
                unit_amount_minor: req.amount_minor,
                total_amount_minor: req.amount_minor,
            }];
            let metadata_json = serde_json::to_string(&json!({
                "sku_id": sku_trimmed,
                "source": "fabushi_miniapp_in_process",
            }))
            .ok();
            let sku_lower = sku_trimmed.to_ascii_lowercase();
            let is_subscription = sku_lower.contains("vip")
                || sku_lower.contains("monthly")
                || sku_lower.contains("yearly");

            let now_ms = chrono::Utc::now().timestamp_millis();
            let now_secs = now_ms / 1000;
            let expires_at_ms = now_ms.saturating_add(DEFAULT_MINIAPP_ORDER_TTL_SECS * 1000);

            let (order, _) = self
                .state
                .db
                .miniapp_create_payment_order(CreatePaymentOrderInput {
                    app_id: &self.app_id,
                    merchant_id: &merchant.merchant_id,
                    out_trade_no: &out_trade_no,
                    idempotency_key: scoped_idem.as_deref(),
                    title,
                    description: Some(req.description.trim()).filter(|s| !s.is_empty()),
                    goods_type,
                    currency: &currency,
                    amount_minor: req.amount_minor,
                    fee_bps: merchant.fee_bps,
                    buyer_open_id: Some(openid),
                    line_items: &line_items,
                    pre_checkout_url: None,
                    notify_url: None,
                    metadata_json: metadata_json.as_deref(),
                    is_subscription,
                    subscription_period_secs: None,
                    expires_at_ms,
                    now_ms,
                })
                .map_err(|err| match err {
                    MiniAppStoreError::Conflict(m) => bridge_err(409, "conflict", m),
                    MiniAppStoreError::InvalidInput(m) => bridge_err(400, "invalid_input", m),
                    other => bridge_err(500, "order_creation_failed", other.to_string()),
                })?;

            let pay_token = sign_pay_token_claims_for_order(&self.state, &order, now_secs)
                .map_err(|e| bridge_err(500, "pay_token_sign_failed", e))?;

            Ok(CreatedPlatformOrder {
                order_id: order.order_id,
                pay_token,
                amount_minor: order.amount_minor,
                currency: order.currency,
                allowed_rails,
                expires_at_unix: order.expires_at_ms / 1000,
            })
        })
    }

    fn get_payment_order_status<'a>(
        &'a self,
        order_id: &'a str,
    ) -> BoxFuture<'a, Result<PlatformOrderStatus, PlatformBridgeError>> {
        Box::pin(async move {
            let clean_id = order_id.trim();
            if clean_id.is_empty() {
                return Err(bridge_err(
                    400,
                    "invalid_order_id",
                    "order_id must not be empty",
                ));
            }
            let mut order = self
                .state
                .db
                .miniapp_get_payment_order(clean_id)
                .map_err(|e| bridge_err(500, "database_error", e.to_string()))?
                .ok_or_else(|| {
                    bridge_err(404, "order_not_found", "MiniApp payment order not found")
                })?;

            let now_ms = chrono::Utc::now().timestamp_millis();
            if now_ms >= order.expires_at_ms
                && matches!(
                    order.status,
                    MiniAppOrderStatus::Created
                        | MiniAppOrderStatus::PendingPay
                        | MiniAppOrderStatus::PreCheckout
                )
            {
                if let Ok(expired) = self.state.db.miniapp_transition_order_status(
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

            let openid = order
                .buyer_open_id
                .clone()
                .or_else(|| {
                    order.buyer_user_id.map(|uid| {
                        derive_miniapp_openid(
                            &self.state.miniapp_identity_secret,
                            &order.app_id,
                            uid.0,
                        )
                    })
                })
                .unwrap_or_default();

            Ok(PlatformOrderStatus {
                order_id: order.order_id,
                app_id: order.app_id,
                openid,
                status: order.status.as_str().to_string(),
                amount_minor: order.amount_minor,
                currency: order.currency,
                rail: order.selected_rail.map(|r| r.as_str().to_string()),
                paid_at_unix: order.paid_at_ms.map(|ms| ms / 1000),
            })
        })
    }
}

/// Builds the mounted `/api/v1/fabushi-miniapp/*` Axum router backed by `state`'s live
/// [`MiniAppStorage`] and [`ServerFabushiPlatformBridge`].
pub fn build_fabushi_miniapp_router(state: Arc<AppState>) -> Router {
    let bot_username = env_non_empty("FABUSHI_BOT_USERNAME")
        .unwrap_or_else(|| DEFAULT_FLAGSHIP_BOT_USERNAME.to_string());
    let short_name = env_non_empty("FABUSHI_MINIAPP_SHORT_NAME")
        .unwrap_or_else(|| DEFAULT_FLAGSHIP_SHORT_NAME.to_string());
    let bot_token = state
        .db
        .get_bot_by_username(&bot_username)
        .ok()
        .flatten()
        .map(|b| b.bot_token)
        .filter(|t| !t.trim().is_empty())
        .or_else(|| env_non_empty("FABUSHI_BOT_TOKEN"))
        .unwrap_or_default();

    let session_secret = env_non_empty("FABUSHI_MINIAPP_SESSION_SECRET")
        .or_else(|| Some(derive_miniapp_session_secret(&state.miniapp_identity_secret)));

    let config = MiniAppServerConfig {
        app_id: FLAGSHIP_APP_ID.to_string(),
        im_server_url: state.config.normalized_public_base_url().to_string(),
        public_node_name: env_non_empty("FABUSHI_MINIAPP_NODE_NAME")
            .unwrap_or_else(|| "Fabushi Primary Relay".to_string()),
        public_node_region: env_non_empty("FABUSHI_MINIAPP_NODE_REGION")
            .unwrap_or_else(|| "global".to_string()),
        bot_token,
        bot_username: bot_username.clone(),
        short_name,
        session_secret,
        relay_nodes_json: env_non_empty("FABUSHI_RELAY_NODES_JSON"),
        ai_base_url: env_non_empty("FABUSHI_AI_BASE_URL"),
        ai_api_key: env_non_empty("FABUSHI_AI_API_KEY"),
        ai_model: env_non_empty("FABUSHI_AI_MODEL"),
    };

    let storage = Arc::clone(&state.fabushi_miniapp_storage);
    let bridge: Arc<dyn FabushiPlatformBridge> = Arc::new(ServerFabushiPlatformBridge::new(
        state,
        FLAGSHIP_APP_ID,
        bot_username,
    ));

    build_miniapp_api_router(storage, bridge, config)
}
