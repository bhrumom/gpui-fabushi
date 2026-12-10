use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::OnceLock;

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use chrono::{DateTime, Datelike, NaiveDate};
use fabushi_subscription::allowance::{
    DAY_MS, clamp_non_negative_debit, compute_allowance_ppm, evaluate_go_windows,
    format_rfc3339_utc, grace_retry_delay_ms, monthly_window_bounds, rolling_window_bounds,
    weekly_window_bounds_utc,
};
use fabushi_subscription::api_keys::{generate_scoped_api_key, hash_api_key, verify_api_key_hash};
use fabushi_subscription::budgets::{
    BudgetActorContext, BudgetSpendKey, billing_source_counts_toward_budget, evaluate_budgets,
    month_window_bounds_utc, policy_matches_model,
};
use fabushi_subscription::catalog::{
    MICROS_PER_USD, ModelCostOverride, calculate_token_cost_micros, lookup_model,
    model_go_monthly_cap_micros, plan_catalog, subscription_price_usd_micros,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, AutoRechargeRule,
    BillingInvoice, BillingPaymentRail, BillingPlanId, BillingSource, BillingSubscriptionInfo,
    BillingSummary, BillingUsageExportRow, BudgetAudienceType, BudgetCoverage, BudgetPer,
    BudgetPolicy, BudgetScope, GoAllowanceWindows, OpenCodeTokenBreakdown, OpenCodeUsageDetail,
    RedeemCodeResponse, ScopedApiKey, UsageCostEnvelope, UsageLimitsInfo, UsageWorkspaceInfo,
    WorkspaceByokProvider,
};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::{ServerDatabase, SqliteResultExt};

const SUBSCRIPTION_PERIOD_DAYS: i64 = 30;
const SUBSCRIPTION_PERIOD_MS: i64 = SUBSCRIPTION_PERIOD_DAYS * DAY_MS;
const DEFAULT_FREE_DAILY_REQUESTS: i64 = 50;
const DEFAULT_FREE_DAILY_TOKENS: i64 = 200_000;
const API_KEY_TOUCH_DEBOUNCE_MS: i64 = 60_000;
const API_KEY_TOUCH_CACHE_CAP: usize = 8_192;
const BYOK_ENC_PREFIX: &str = "enc:v1:";

fn should_flush_api_key_touch(key_id: &str, now_ms: i64) -> bool {
    static LAST_TOUCH: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    let cache = LAST_TOUCH.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock();
    if let Some(&prev) = map.get(key_id) {
        if now_ms.saturating_sub(prev) < API_KEY_TOUCH_DEBOUNCE_MS {
            return false;
        }
    }
    if map.len() >= API_KEY_TOUCH_CACHE_CAP {
        map.retain(|_, ts| now_ms.saturating_sub(*ts) < API_KEY_TOUCH_DEBOUNCE_MS * 5);
        if map.len() >= API_KEY_TOUCH_CACHE_CAP {
            map.clear();
        }
    }
    map.insert(key_id.to_string(), now_ms);
    true
}

fn derive_byok_key_from_bytes(material: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi:byok:master:v1:");
    hasher.update(material);
    hasher.finalize().into()
}

fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for (idx, chunk) in bytes.chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

fn parse_byok_key_file_bytes(raw: &[u8]) -> Result<[u8; 32]> {
    if raw.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(raw);
        return Ok(derive_byok_key_from_bytes(&arr));
    }
    if let Ok(as_str) = std::str::from_utf8(raw)
        && let Some(decoded) = decode_hex_32(as_str)
    {
        return Ok(derive_byok_key_from_bytes(&decoded));
    }
    Err(TelegramError::Internal(
        "BYOK master key file is corrupted or has invalid length; expected 32 raw bytes or 64 hex chars"
            .into(),
    ))
}

fn byok_sibling_key_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".byok.key");
    PathBuf::from(os)
}

struct TempKeyFileGuard(PathBuf);

impl Drop for TempKeyFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Loads an existing BYOK master key from `key_path`, or atomically creates a new owner-only
/// (`0600`) key file by writing and syncing a unique sibling temp file and linking it into
/// `key_path` via `hard_link`.
///
/// Using a synced sibling temp file + `hard_link` eliminates the TOCTOU window where concurrent
/// startups observe `AlreadyExists` and read 0 bytes before the creator finishes writing, while
/// guaranteeing an existing key file is never overwritten.
pub fn load_or_create_byok_key_file(key_path: &Path) -> Result<[u8; 32]> {
    match std::fs::read(key_path) {
        Ok(raw) => return parse_byok_key_file_bytes(&raw),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            return Err(TelegramError::Internal(format!(
                "Failed to read BYOK master key file '{}': {e} (set FABUSHI_BILLING_SECRET_KEY or fix file permissions)",
                key_path.display()
            )));
        }
    }

    let mut random_material = [0u8; 32];
    getrandom::getrandom(&mut random_material)
        .map_err(|e| TelegramError::Internal(format!("BYOK master key RNG failed: {e}")))?;
    let mut hex_encoded = String::with_capacity(64);
    for b in random_material {
        use std::fmt::Write as _;
        let _ = write!(hex_encoded, "{b:02x}");
    }

    let mut tmp_os = key_path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp.{}", Uuid::new_v4().simple()));
    let tmp_path = PathBuf::from(tmp_os);
    let _tmp_guard = TempKeyFileGuard(tmp_path.clone());

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }

    {
        let mut file = opts.open(&tmp_path).map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to create temporary BYOK master key file '{}': {e} (set FABUSHI_BILLING_SECRET_KEY in production)",
                tmp_path.display()
            ))
        })?;
        file.write_all(hex_encoded.as_bytes()).map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to write temporary BYOK master key file '{}': {e}",
                tmp_path.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.sync_all().map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to sync temporary BYOK master key file '{}': {e}",
                tmp_path.display()
            ))
        })?;
    }

    match std::fs::hard_link(&tmp_path, key_path) {
        Ok(()) => {
            #[cfg(unix)]
            if let Some(parent) = key_path.parent().filter(|p| !p.as_os_str().is_empty())
                && let Ok(dir) = std::fs::File::open(parent)
            {
                let _ = dir.sync_all();
            }
            Ok(derive_byok_key_from_bytes(&random_material))
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let raw = std::fs::read(key_path).map_err(|read_err| {
                TelegramError::Internal(format!(
                    "Failed to read concurrently initialized BYOK master key file '{}': {read_err}",
                    key_path.display()
                ))
            })?;
            parse_byok_key_file_bytes(&raw)
        }
        Err(e) => Err(TelegramError::Internal(format!(
            "Failed to atomically publish BYOK master key file '{}': {e} (set FABUSHI_BILLING_SECRET_KEY in production)",
            key_path.display()
        ))),
    }
}

fn sqlite_main_db_path(conn: &Connection) -> Result<Option<PathBuf>> {
    let mut stmt = conn.prepare("PRAGMA database_list").map_db()?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })
        .map_db()?;
    for row in rows {
        let (name, file) = row.map_db()?;
        if name == "main" {
            let trimmed = file.trim();
            if !trimmed.is_empty() {
                return Ok(Some(PathBuf::from(trimmed)));
            }
        }
    }
    Ok(None)
}

/// Resolves the 32-byte ChaCha20-Poly1305 master key used to encrypt workspace BYOK secrets at rest.
///
/// Priority:
/// 1. Configured environment secret (`FABUSHI_BILLING_SECRET_KEY`, `FABUSHI_VAULT_MASTER_KEY`,
///    `JWT_SECRET`, or `SERVER_SECRET_KEY`).
/// 2. Auto-generated owner-only (`0600`) random 32-byte key file persisted alongside the SQLite DB
///    (`<db_path>.byok.key`).
///
/// Strictly fail-closed: NEVER falls back to a static hardcoded literal.
fn derive_byok_master_key(conn: &Connection) -> Result<[u8; 32]> {
    if let Some(seed) = [
        "FABUSHI_BILLING_SECRET_KEY",
        "FABUSHI_VAULT_MASTER_KEY",
        "JWT_SECRET",
        "SERVER_SECRET_KEY",
    ]
    .iter()
    .find_map(|var| {
        std::env::var(var)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }) {
        return Ok(derive_byok_key_from_bytes(seed.as_bytes()));
    }

    let db_path = sqlite_main_db_path(conn)?.ok_or_else(|| {
        TelegramError::Internal(
            "FABUSHI_BILLING_SECRET_KEY is not set and SQLite database has no file path for persistent key storage"
                .into(),
        )
    })?;
    let key_path = byok_sibling_key_path(&db_path);
    load_or_create_byok_key_file(&key_path)
}

fn encrypt_byok_secret(
    key: &[u8; 32],
    workspace_id: &str,
    slug: &str,
    plaintext: &str,
) -> Result<String> {
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| TelegramError::Internal(format!("BYOK cipher init failed: {e}")))?;
    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| TelegramError::Internal(format!("BYOK RNG failed: {e}")))?;
    let aad = format!("fabushi:byok:v1:{workspace_id}:{slug}");
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| TelegramError::Internal(format!("BYOK encryption failed: {e}")))?;
    let mut blob = Vec::with_capacity(12 + ct.len());
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ct);
    Ok(format!(
        "{BYOK_ENC_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    ))
}

fn decrypt_byok_secret(
    key: &[u8; 32],
    workspace_id: &str,
    slug: &str,
    stored: &str,
) -> Result<String> {
    let Some(b64) = stored.strip_prefix(BYOK_ENC_PREFIX) else {
        // Legacy plaintext row fallback for non-destructive read migration.
        return Ok(stored.to_string());
    };
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| TelegramError::Internal(format!("BYOK ciphertext decode failed: {e}")))?;
    if blob.len() < 13 {
        return Err(TelegramError::Internal("BYOK ciphertext truncated".into()));
    }
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| TelegramError::Internal(format!("BYOK cipher init failed: {e}")))?;
    let aad = format!("fabushi:byok:v1:{workspace_id}:{slug}");
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&blob[..12]),
            Payload {
                msg: &blob[12..],
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| TelegramError::Internal(format!("BYOK decryption failed: {e}")))?;
    String::from_utf8(plain)
        .map_err(|e| TelegramError::Internal(format!("BYOK secret invalid UTF-8: {e}")))
}

/// Migration V51: Self-hosted AI subscription, credit ledger, atomic reservation,
/// Go 3-window allowances, workspace budgets, scoped API keys, BYOK providers,
/// webhook replay guard, and provider credentials tables.
pub const MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS: &str = r#"
CREATE TABLE IF NOT EXISTS billing_workspaces (
    workspace_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    plan_tier TEXT NOT NULL DEFAULT 'free',
    currency TEXT NOT NULL DEFAULT 'USD',
    credit_balance_micros INTEGER NOT NULL DEFAULT 0,
    credit_limit_micros INTEGER NOT NULL DEFAULT 0,
    invoiced_billing INTEGER NOT NULL DEFAULT 0,
    extra_usage_enabled INTEGER NOT NULL DEFAULT 0,
    pay_sub_with_credit INTEGER NOT NULL DEFAULT 0,
    stripe_customer_id TEXT,
    alipay_agreement_no TEXT,
    auto_recharge_json TEXT,
    privacy_regions_json TEXT,
    allow_training_models INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_workspaces_owner ON billing_workspaces(owner_user_id);

CREATE TABLE IF NOT EXISTS billing_workspace_members (
    workspace_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    role TEXT NOT NULL DEFAULT 'member',
    tags_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'active',
    joined_at_ms INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, user_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_ws_members_user ON billing_workspace_members(user_id);

CREATE TABLE IF NOT EXISTS billing_subscriptions (
    sub_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    subscriber_user_id INTEGER NOT NULL,
    plan_id TEXT NOT NULL,
    status TEXT NOT NULL,
    seat_count INTEGER NOT NULL DEFAULT 1,
    payment_rail TEXT NOT NULL,
    external_sub_id TEXT,
    current_period_start_ms INTEGER NOT NULL,
    current_period_end_ms INTEGER NOT NULL,
    cancel_at_period_end INTEGER NOT NULL DEFAULT 0,
    retry_attempt INTEGER NOT NULL DEFAULT 0,
    next_retry_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_subs_ws ON billing_subscriptions(workspace_id, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_billing_subs_ext ON billing_subscriptions(external_sub_id);
CREATE INDEX IF NOT EXISTS idx_billing_subs_due ON billing_subscriptions(status, current_period_end_ms, next_retry_at_ms);

CREATE TABLE IF NOT EXISTS billing_credit_ledger (
    entry_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    amount_micros INTEGER NOT NULL,
    fee_micros INTEGER NOT NULL DEFAULT 0,
    balance_after_micros INTEGER NOT NULL,
    idempotency_key TEXT UNIQUE,
    reference_id TEXT,
    description TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_ledger_ws_time ON billing_credit_ledger(workspace_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS billing_usage_reservations (
    reservation_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    request_id TEXT NOT NULL UNIQUE,
    billing_source TEXT NOT NULL,
    model_id TEXT NOT NULL,
    reserved_micros INTEGER NOT NULL DEFAULT 0,
    reserved_allowance_ppm INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    provider_response_id TEXT UNIQUE,
    expires_at_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_res_ws_state ON billing_usage_reservations(workspace_id, state, expires_at_ms);
CREATE INDEX IF NOT EXISTS idx_billing_res_expires ON billing_usage_reservations(state, expires_at_ms);

CREATE TABLE IF NOT EXISTS billing_go_allowance_windows (
    workspace_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    window_kind TEXT NOT NULL,
    window_start_ms INTEGER NOT NULL,
    window_end_ms INTEGER NOT NULL,
    used_ppm INTEGER NOT NULL DEFAULT 0,
    reserved_ppm INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace_id, user_id, window_kind, window_start_ms)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_go_win_lookup ON billing_go_allowance_windows(workspace_id, user_id, window_kind, window_end_ms DESC);

CREATE TABLE IF NOT EXISTS billing_usage_events (
    event_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    api_key_id TEXT,
    session_id TEXT,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    billing_source TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_5m_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_1h_tokens INTEGER NOT NULL DEFAULT 0,
    list_cost_micros INTEGER NOT NULL DEFAULT 0,
    charged_micros INTEGER NOT NULL DEFAULT 0,
    allowance_ppm INTEGER NOT NULL DEFAULT 0,
    upstream_cost_micros INTEGER NOT NULL DEFAULT 0,
    caller_kind TEXT NOT NULL DEFAULT 'gateway',
    ttft_ms INTEGER,
    duration_ms INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_usage_ws_time ON billing_usage_events(workspace_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_billing_usage_ws_user_time ON billing_usage_events(workspace_id, user_id, created_at_ms);

CREATE TABLE IF NOT EXISTS billing_budget_policies (
    policy_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    name TEXT,
    audience_type TEXT NOT NULL,
    audience_targets_json TEXT NOT NULL DEFAULT '[]',
    scope TEXT NOT NULL,
    per TEXT NOT NULL,
    coverage TEXT NOT NULL,
    models_json TEXT NOT NULL DEFAULT '[]',
    vendors_json TEXT NOT NULL DEFAULT '[]',
    input_price_floor_micros INTEGER,
    monthly_limit_micros INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_budgets_ws ON billing_budget_policies(workspace_id, enabled);

CREATE TABLE IF NOT EXISTS billing_invoices (
    invoice_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    order_id TEXT,
    entry_kind TEXT NOT NULL,
    rail TEXT NOT NULL,
    external_invoice_id TEXT,
    currency TEXT NOT NULL DEFAULT 'USD',
    subtotal_micros INTEGER NOT NULL,
    fee_micros INTEGER NOT NULL DEFAULT 0,
    total_micros INTEGER NOT NULL,
    credited_usd_micros INTEGER,
    duration_days INTEGER,
    status TEXT NOT NULL,
    pdf_url TEXT,
    receipt_url TEXT,
    due_at_ms INTEGER,
    paid_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_invoices_ws ON billing_invoices(workspace_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_billing_invoices_order ON billing_invoices(order_id);

CREATE TABLE IF NOT EXISTS billing_api_keys (
    key_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    owner_user_id INTEGER NOT NULL,
    account_kind TEXT NOT NULL,
    name TEXT NOT NULL,
    key_prefix TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    permission_level TEXT NOT NULL,
    scopes_json TEXT NOT NULL DEFAULT '[]',
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER,
    last_used_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_billing_api_keys_ws ON billing_api_keys(workspace_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_billing_api_keys_owner ON billing_api_keys(owner_user_id);

CREATE TABLE IF NOT EXISTS billing_webhook_events (
    provider TEXT NOT NULL,
    event_id TEXT NOT NULL,
    payload_sha256 TEXT NOT NULL,
    processed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider, event_id)
) STRICT;

CREATE TABLE IF NOT EXISTS provider_credentials (
    credential_id TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL,
    integration_id TEXT NOT NULL,
    label TEXT NOT NULL,
    value_kind TEXT NOT NULL,
    method_id TEXT NOT NULL,
    encrypted_payload BLOB NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    active INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_provider_credentials_user_int ON provider_credentials(user_id, integration_id);

CREATE TABLE IF NOT EXISTS billing_workspace_byok_providers (
    workspace_id TEXT NOT NULL,
    slug TEXT NOT NULL,
    provider_kind TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key_secret TEXT NOT NULL,
    send_identity INTEGER NOT NULL DEFAULT 0,
    custom_cost_json TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, slug)
) STRICT;
"#;

/// Workspace billing account record stored in `billing_workspaces`.
#[derive(Debug, Clone)]
pub struct BillingWorkspaceRecord {
    pub workspace_id: String,
    pub owner_user_id: UserId,
    pub name: String,
    pub plan_tier: BillingPlanId,
    pub currency: String,
    pub credit_balance_micros: i64,
    pub credit_limit_micros: i64,
    pub invoiced_billing: bool,
    pub extra_usage_enabled: bool,
    pub pay_sub_with_credit: bool,
    pub stripe_customer_id: Option<String>,
    pub alipay_agreement_no: Option<String>,
    pub auto_recharge: Option<AutoRechargeRule>,
    pub privacy_regions: Vec<String>,
    pub allow_training_models: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Workspace member record stored in `billing_workspace_members`.
#[derive(Debug, Clone)]
pub struct BillingMemberRecord {
    pub workspace_id: String,
    pub user_id: UserId,
    pub role: String,
    pub tags: Vec<String>,
    pub status: String,
    pub joined_at_ms: i64,
}

/// Immutable credit ledger entry stored in `billing_credit_ledger`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingCreditLedgerEntry {
    pub entry_id: String,
    pub workspace_id: String,
    pub user_id: u64,
    pub kind: String,
    pub amount_micros: i64,
    pub fee_micros: i64,
    pub balance_after_micros: i64,
    pub idempotency_key: Option<String>,
    pub reference_id: Option<String>,
    pub description: String,
    pub created_at_ms: i64,
}

/// Structured metadata persisted inside `billing_workspace_byok_providers.custom_cost_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BillingByokCustomConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_per_million_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_per_million_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_per_million_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_million_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_5m_per_million_micros: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_million_micros: Option<i64>,
}

impl BillingByokCustomConfig {
    pub fn to_cost_override(&self) -> Option<ModelCostOverride> {
        let input = self.input_per_million_micros?;
        let output = self.output_per_million_micros?;
        Some(ModelCostOverride {
            input_per_million_micros: input,
            output_per_million_micros: output,
            reasoning_per_million_micros: self.reasoning_per_million_micros,
            cache_read_per_million_micros: self.cache_read_per_million_micros.unwrap_or(0),
            cache_write_5m_per_million_micros: self.cache_write_5m_per_million_micros.unwrap_or(0),
            cache_write_1h_per_million_micros: self.cache_write_1h_per_million_micros.unwrap_or(0),
            long_context: None,
        })
    }
}

/// Full internal workspace BYOK provider row (including upstream secret for gateway forwarding).
#[derive(Debug, Clone)]
pub struct BillingByokProviderRecord {
    pub workspace_id: String,
    pub slug: String,
    pub provider_kind: String,
    pub display_name: String,
    pub base_url: String,
    pub api_key_secret: String,
    pub send_identity: bool,
    pub models: Vec<String>,
    pub custom_cost: Option<ModelCostOverride>,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl BillingByokProviderRecord {
    pub fn to_public_dto(&self) -> WorkspaceByokProvider {
        WorkspaceByokProvider {
            slug: self.slug.clone(),
            workspace_id: self.workspace_id.clone(),
            provider_kind: self.provider_kind.clone(),
            display_name: self.display_name.clone(),
            base_url: if self.base_url.trim().is_empty() {
                None
            } else {
                Some(self.base_url.clone())
            },
            send_identity: self.send_identity,
            enabled: self.enabled,
            models: self.models.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }
}

/// Pre-flight inference quota reservation input.
#[derive(Debug, Clone)]
pub struct ReserveQuotaRequest {
    pub workspace_id: String,
    pub user_id: UserId,
    pub api_key_id: Option<String>,
    pub is_service_account: bool,
    pub request_id: String,
    pub model_id: String,
    pub provider_id: String,
    pub preferred_source: Option<BillingSource>,
    pub estimated_tokens: OpenCodeTokenBreakdown,
    pub custom_cost_override: Option<ModelCostOverride>,
    pub reservation_ttl_ms: i64,
    pub now_ms: i64,
}

/// Successful atomic quota reservation result.
#[derive(Debug, Clone)]
pub struct ReserveQuotaOutcome {
    pub reservation_id: String,
    pub request_id: String,
    pub workspace_id: String,
    pub billing_source: BillingSource,
    pub is_extra_usage: bool,
    pub reserved_micros: i64,
    pub reserved_allowance_ppm: i64,
    pub expires_at_ms: i64,
    pub already_existed: bool,
}

/// Structured billing rejection returned by `billing_reserve_inference_quota`.
#[derive(Debug, Clone)]
pub enum BillingRejection {
    PolicyBudgetExceeded {
        policy_id: String,
        resets_at: String,
        resets_at_ms: i64,
        retry_after_secs: u64,
    },
    FreeLimitExceeded {
        workspace_id: String,
        resets_at: String,
        resets_at_ms: i64,
        retry_after_secs: u64,
    },
    GoLimitExceeded {
        workspace_id: String,
        workspace_name: String,
        limit_name: String,
        resets_at: String,
        resets_at_ms: i64,
        retry_after_secs: u64,
    },
    InsufficientFunds {
        workspace_id: String,
        available_micros: i64,
        required_micros: i64,
    },
    EntitlementRequired {
        reason: String,
    },
    Database(String),
}

/// Post-flight atomic usage capture input.
#[derive(Debug, Clone)]
pub struct CaptureUsageRequest {
    pub reservation_id: String,
    pub provider_response_id: String,
    pub api_key_id: Option<String>,
    pub session_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub tokens: OpenCodeTokenBreakdown,
    pub custom_cost_override: Option<ModelCostOverride>,
    pub ttft_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub now_ms: i64,
}

/// Post-flight atomic usage capture outcome including `UsageCostEnvelope`.
#[derive(Debug, Clone)]
pub struct CaptureUsageOutcome {
    pub event_id: String,
    pub reservation_id: String,
    pub billing_source: BillingSource,
    pub list_cost_micros: i64,
    pub charged_micros: i64,
    pub allowance_ppm: i64,
    pub balance_after_micros: i64,
    pub auto_recharge_triggered: bool,
    pub deduplicated: bool,
    pub envelope: UsageCostEnvelope,
}

/// Input payload to create a workspace budget policy.
#[derive(Debug, Clone)]
pub struct CreateBudgetPolicyInput {
    pub name: Option<String>,
    pub audience_type: BudgetAudienceType,
    pub audience_targets: Vec<String>,
    pub scope: BudgetScope,
    pub per: BudgetPer,
    pub coverage: BudgetCoverage,
    pub models: Vec<String>,
    pub vendors: Vec<String>,
    pub input_price_floor_micros: Option<i64>,
    pub monthly_limit_micros: i64,
    pub enabled: bool,
}

/// Partial update payload for a workspace budget policy.
#[derive(Debug, Clone, Default)]
pub struct UpdateBudgetPolicyInput {
    pub name: Option<Option<String>>,
    pub audience_type: Option<BudgetAudienceType>,
    pub audience_targets: Option<Vec<String>>,
    pub scope: Option<BudgetScope>,
    pub per: Option<BudgetPer>,
    pub coverage: Option<BudgetCoverage>,
    pub models: Option<Vec<String>>,
    pub vendors: Option<Vec<String>>,
    pub input_price_floor_micros: Option<Option<i64>>,
    pub monthly_limit_micros: Option<i64>,
    pub enabled: Option<bool>,
}

/// Input payload to mint a new workspace scoped API key (`fb_sk_*`).
#[derive(Debug, Clone)]
pub struct CreateApiKeyInput {
    pub workspace_id: String,
    pub owner_user_id: UserId,
    pub account_kind: ApiKeyAccountKind,
    pub name: String,
    pub permission_level: ApiKeyPermissionLevel,
    pub scopes: Vec<ApiKeyResourceScope>,
    pub expires_at_ms: Option<i64>,
}

/// Input payload to upsert a workspace BYOK provider (`console-<slug>`).
#[derive(Debug, Clone)]
pub struct UpsertByokProviderInput {
    pub workspace_id: String,
    pub slug: String,
    pub provider_kind: String,
    pub display_name: Option<String>,
    pub base_url: String,
    pub api_key_secret: Option<String>,
    pub send_identity: bool,
    pub models: Vec<String>,
    pub custom_cost: Option<ModelCostOverride>,
    pub enabled: bool,
}

/// Outcome of a credit-funded subscription renewal attempt (`+1d/+3d/+7d` grace retry machine).
#[derive(Debug, Clone)]
pub struct BillingRenewalOutcome {
    pub renewed: bool,
    pub subscription: BillingSubscriptionInfo,
    pub workspace_plan_tier: BillingPlanId,
    pub balance_after_micros: i64,
}

/// Returns the deterministic personal workspace ID for a user (`ws_user_<uid>`).
pub fn personal_workspace_id(user_id: UserId) -> String {
    format!("ws_user_{}", user_id.0)
}

fn audience_type_to_str(v: BudgetAudienceType) -> &'static str {
    match v {
        BudgetAudienceType::Workspace => "workspace",
        BudgetAudienceType::AllMembers => "all_members",
        BudgetAudienceType::Tagged => "tagged",
        BudgetAudienceType::Members => "members",
        BudgetAudienceType::AllServiceAccounts => "all_service_accounts",
        BudgetAudienceType::ServiceAccounts => "service_accounts",
    }
}

fn parse_audience_type(s: &str) -> BudgetAudienceType {
    match s.trim().to_ascii_lowercase().as_str() {
        "all_members" => BudgetAudienceType::AllMembers,
        "tagged" => BudgetAudienceType::Tagged,
        "members" => BudgetAudienceType::Members,
        "all_service_accounts" => BudgetAudienceType::AllServiceAccounts,
        "service_accounts" => BudgetAudienceType::ServiceAccounts,
        _ => BudgetAudienceType::Workspace,
    }
}

fn budget_scope_to_str(v: BudgetScope) -> &'static str {
    match v {
        BudgetScope::Each => "each",
        BudgetScope::Combined => "combined",
    }
}

fn parse_budget_scope(s: &str) -> BudgetScope {
    match s.trim().to_ascii_lowercase().as_str() {
        "each" => BudgetScope::Each,
        _ => BudgetScope::Combined,
    }
}

fn budget_per_to_str(v: BudgetPer) -> &'static str {
    match v {
        BudgetPer::Set => "set",
        BudgetPer::Model => "model",
    }
}

fn parse_budget_per(s: &str) -> BudgetPer {
    match s.trim().to_ascii_lowercase().as_str() {
        "model" => BudgetPer::Model,
        _ => BudgetPer::Set,
    }
}

fn budget_coverage_to_str(v: BudgetCoverage) -> &'static str {
    match v {
        BudgetCoverage::All => "all",
        BudgetCoverage::Models => "models",
    }
}

fn parse_budget_coverage(s: &str) -> BudgetCoverage {
    match s.trim().to_ascii_lowercase().as_str() {
        "models" => BudgetCoverage::Models,
        _ => BudgetCoverage::All,
    }
}

fn account_kind_to_str(v: ApiKeyAccountKind) -> &'static str {
    match v {
        ApiKeyAccountKind::Personal => "personal",
        ApiKeyAccountKind::ServiceAccount => "service_account",
    }
}

fn parse_account_kind(s: &str) -> ApiKeyAccountKind {
    match s.trim().to_ascii_lowercase().as_str() {
        "service_account" => ApiKeyAccountKind::ServiceAccount,
        _ => ApiKeyAccountKind::Personal,
    }
}

fn perm_level_to_str(v: ApiKeyPermissionLevel) -> &'static str {
    match v {
        ApiKeyPermissionLevel::All => "all",
        ApiKeyPermissionLevel::Restricted => "restricted",
        ApiKeyPermissionLevel::ReadOnly => "read_only",
    }
}

fn parse_perm_level(s: &str) -> ApiKeyPermissionLevel {
    match s.trim().to_ascii_lowercase().as_str() {
        "all" => ApiKeyPermissionLevel::All,
        "read_only" => ApiKeyPermissionLevel::ReadOnly,
        _ => ApiKeyPermissionLevel::Restricted,
    }
}

fn utc_day_bounds_ms(now_ms: i64) -> (i64, i64) {
    let dt = DateTime::from_timestamp_millis(now_ms).unwrap_or(DateTime::UNIX_EPOCH);
    let start_ms = NaiveDate::from_ymd_opt(dt.year(), dt.month(), dt.day())
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| ndt.and_utc().timestamp_millis())
        .unwrap_or(0);
    (start_ms, start_ms.saturating_add(DAY_MS))
}

fn free_daily_request_limit() -> i64 {
    std::env::var("FREE_DAILY_REQUEST_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_FREE_DAILY_REQUESTS)
}

fn free_daily_token_limit() -> i64 {
    std::env::var("FREE_DAILY_TOKEN_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_FREE_DAILY_TOKENS)
}

fn default_go_cap_micros(plan: BillingPlanId) -> i64 {
    match plan {
        BillingPlanId::Go => 15 * MICROS_PER_USD,
        BillingPlanId::GoPlus => 60 * MICROS_PER_USD,
        BillingPlanId::GoTeam => 20 * MICROS_PER_USD,
        BillingPlanId::Free | BillingPlanId::Credits => 15 * MICROS_PER_USD,
    }
}

fn plan_to_go_source(plan: BillingPlanId) -> Option<BillingSource> {
    match plan {
        BillingPlanId::Go => Some(BillingSource::Go),
        BillingPlanId::GoPlus => Some(BillingSource::GoPlus),
        BillingPlanId::GoTeam => Some(BillingSource::GoTeam),
        BillingPlanId::Free | BillingPlanId::Credits => None,
    }
}

fn go_source_to_plan(source: BillingSource) -> Option<BillingPlanId> {
    match source {
        BillingSource::Go => Some(BillingPlanId::Go),
        BillingSource::GoPlus => Some(BillingPlanId::GoPlus),
        BillingSource::GoTeam => Some(BillingPlanId::GoTeam),
        BillingSource::Free | BillingSource::Balance | BillingSource::Byok => None,
    }
}

fn workspace_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BillingWorkspaceRecord> {
    let plan_raw: String = row.get(3)?;
    let auto_recharge_raw: Option<String> = row.get(12)?;
    let privacy_raw: Option<String> = row.get(13)?;
    Ok(BillingWorkspaceRecord {
        workspace_id: row.get(0)?,
        owner_user_id: UserId(row.get::<_, i64>(1)? as u64),
        name: row.get(2)?,
        plan_tier: BillingPlanId::from_str(&plan_raw).unwrap_or(BillingPlanId::Free),
        currency: row.get(4)?,
        credit_balance_micros: row.get(5)?,
        credit_limit_micros: row.get(6)?,
        invoiced_billing: row.get::<_, i64>(7)? != 0,
        extra_usage_enabled: row.get::<_, i64>(8)? != 0,
        pay_sub_with_credit: row.get::<_, i64>(9)? != 0,
        stripe_customer_id: row.get(10)?,
        alipay_agreement_no: row.get(11)?,
        auto_recharge: auto_recharge_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<AutoRechargeRule>(raw).ok()),
        privacy_regions: privacy_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default(),
        allow_training_models: row.get::<_, i64>(14)? != 0,
        created_at_ms: row.get(15)?,
        updated_at_ms: row.get(16)?,
    })
}

fn subscription_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BillingSubscriptionInfo> {
    let plan_raw: String = row.get(3)?;
    let rail_raw: String = row.get(6)?;
    Ok(BillingSubscriptionInfo {
        sub_id: row.get(0)?,
        workspace_id: row.get(1)?,
        subscriber_user_id: row.get::<_, i64>(2)? as u64,
        plan_id: BillingPlanId::from_str(&plan_raw).unwrap_or(BillingPlanId::Go),
        status: row.get(4)?,
        seat_count: row.get::<_, i64>(5)?.max(1) as u32,
        payment_rail: BillingPaymentRail::from_str(&rail_raw).unwrap_or(BillingPaymentRail::Stripe),
        external_sub_id: row.get(7)?,
        current_period_start_ms: row.get(8)?,
        current_period_end_ms: row.get(9)?,
        cancel_at_period_end: row.get::<_, i64>(10)? != 0,
        retry_attempt: row.get::<_, i64>(11)?.max(0) as u32,
        next_retry_at_ms: row.get(12)?,
        created_at_ms: row.get(13)?,
        updated_at_ms: row.get(14)?,
    })
}

fn invoice_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BillingInvoice> {
    let rail_raw: String = row.get(4)?;
    let duration_days_raw: Option<i64> = row.get(17)?;
    Ok(BillingInvoice {
        invoice_id: row.get(0)?,
        workspace_id: row.get(1)?,
        order_id: row.get(2)?,
        entry_kind: row.get(3)?,
        rail: BillingPaymentRail::from_str(&rail_raw).unwrap_or(BillingPaymentRail::Stripe),
        external_invoice_id: row.get(5)?,
        currency: row.get(6)?,
        subtotal_micros: row.get(7)?,
        fee_micros: row.get(8)?,
        total_micros: row.get(9)?,
        status: row.get(10)?,
        pdf_url: row.get(11)?,
        receipt_url: row.get(12)?,
        due_at_ms: row.get(13)?,
        paid_at_ms: row.get(14)?,
        created_at_ms: row.get(15)?,
        credited_usd_micros: row.get(16)?,
        duration_days: duration_days_raw.and_then(|d| u32::try_from(d).ok()).filter(|&d| d > 0),
    })
}

fn budget_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(Option<String>, BudgetPolicy)> {
    let name: Option<String> = row.get(2)?;
    let audience_raw: String = row.get(3)?;
    let targets_raw: String = row.get(4)?;
    let scope_raw: String = row.get(5)?;
    let per_raw: String = row.get(6)?;
    let coverage_raw: String = row.get(7)?;
    let models_raw: String = row.get(8)?;
    let vendors_raw: String = row.get(9)?;
    Ok((
        name,
        BudgetPolicy {
            policy_id: row.get(0)?,
            workspace_id: row.get(1)?,
            audience_type: parse_audience_type(&audience_raw),
            audience_targets: serde_json::from_str(&targets_raw).unwrap_or_default(),
            scope: parse_budget_scope(&scope_raw),
            per: parse_budget_per(&per_raw),
            coverage: parse_budget_coverage(&coverage_raw),
            models: serde_json::from_str(&models_raw).unwrap_or_default(),
            vendors: serde_json::from_str(&vendors_raw).unwrap_or_default(),
            input_price_floor_micros: row.get(10)?,
            monthly_limit_micros: row.get(11)?,
            enabled: row.get::<_, i64>(12)? != 0,
            created_at_ms: row.get(13)?,
            updated_at_ms: row.get(14)?,
        },
    ))
}

fn api_key_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScopedApiKey> {
    let account_raw: String = row.get(3)?;
    let perm_raw: String = row.get(6)?;
    let scopes_raw: String = row.get(7)?;
    let scopes = serde_json::from_str::<Vec<String>>(&scopes_raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| ApiKeyResourceScope::from_str(&s).ok())
        .collect();
    Ok(ScopedApiKey {
        key_id: row.get(0)?,
        workspace_id: row.get(1)?,
        owner_user_id: row.get::<_, i64>(2)? as u64,
        account_kind: parse_account_kind(&account_raw),
        name: row.get(4)?,
        key_prefix: row.get(5)?,
        permission_level: parse_perm_level(&perm_raw),
        scopes,
        expires_at_ms: row.get(8)?,
        revoked_at_ms: row.get(9)?,
        last_used_at_ms: row.get(10)?,
        created_at_ms: row.get(11)?,
        secret_once: None,
    })
}

struct RawByokProviderRow {
    workspace_id: String,
    slug: String,
    provider_kind: String,
    display_name: String,
    base_url: String,
    stored_secret: String,
    send_identity: bool,
    models: Vec<String>,
    custom_cost: Option<ModelCostOverride>,
    enabled: bool,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl RawByokProviderRow {
    fn to_public_dto(&self) -> WorkspaceByokProvider {
        WorkspaceByokProvider {
            slug: self.slug.clone(),
            workspace_id: self.workspace_id.clone(),
            provider_kind: self.provider_kind.clone(),
            display_name: self.display_name.clone(),
            base_url: if self.base_url.trim().is_empty() {
                None
            } else {
                Some(self.base_url.clone())
            },
            send_identity: self.send_identity,
            enabled: self.enabled,
            models: self.models.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }

    fn decrypt_into_record(self, master_key: &[u8; 32]) -> Result<BillingByokProviderRecord> {
        let api_key_secret =
            decrypt_byok_secret(master_key, &self.workspace_id, &self.slug, &self.stored_secret)?;
        Ok(BillingByokProviderRecord {
            workspace_id: self.workspace_id,
            slug: self.slug,
            provider_kind: self.provider_kind,
            display_name: self.display_name,
            base_url: self.base_url,
            api_key_secret,
            send_identity: self.send_identity,
            models: self.models,
            custom_cost: self.custom_cost,
            enabled: self.enabled,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

fn raw_byok_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawByokProviderRow> {
    let workspace_id: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let stored_secret: String = row.get(4)?;
    let custom_raw: Option<String> = row.get(6)?;
    let custom_cfg: BillingByokCustomConfig = custom_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let display_name = custom_cfg
        .display_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("console-{slug}"));
    Ok(RawByokProviderRow {
        workspace_id,
        slug,
        provider_kind: row.get(2)?,
        display_name,
        base_url: row.get(3)?,
        stored_secret,
        send_identity: row.get::<_, i64>(5)? != 0,
        models: custom_cfg.models.clone(),
        custom_cost: custom_cfg.to_cost_override(),
        enabled: row.get::<_, i64>(7)? != 0,
        created_at_ms: row.get(8)?,
        updated_at_ms: row.get(9)?,
    })
}

const WORKSPACE_SELECT_COLS: &str = "workspace_id, owner_user_id, name, plan_tier, currency, \
    credit_balance_micros, credit_limit_micros, invoiced_billing, extra_usage_enabled, \
    pay_sub_with_credit, stripe_customer_id, alipay_agreement_no, auto_recharge_json, \
    privacy_regions_json, allow_training_models, created_at_ms, updated_at_ms";

const SUB_SELECT_COLS: &str = "sub_id, workspace_id, subscriber_user_id, plan_id, status, \
    seat_count, payment_rail, external_sub_id, current_period_start_ms, current_period_end_ms, \
    cancel_at_period_end, retry_attempt, next_retry_at_ms, created_at_ms, updated_at_ms";

const INVOICE_SELECT_COLS: &str = "invoice_id, workspace_id, order_id, entry_kind, rail, \
    external_invoice_id, currency, subtotal_micros, fee_micros, total_micros, status, \
    pdf_url, receipt_url, due_at_ms, paid_at_ms, created_at_ms, credited_usd_micros, duration_days";

const BUDGET_SELECT_COLS: &str = "policy_id, workspace_id, name, audience_type, \
    audience_targets_json, scope, per, coverage, models_json, vendors_json, \
    input_price_floor_micros, monthly_limit_micros, enabled, created_at_ms, updated_at_ms";

const API_KEY_SELECT_COLS: &str = "key_id, workspace_id, owner_user_id, account_kind, name, \
    key_prefix, permission_level, scopes_json, expires_at_ms, revoked_at_ms, last_used_at_ms, \
    created_at_ms";

fn ensure_personal_workspace_tx(
    tx: &Transaction<'_>,
    user_id: UserId,
    display_name: &str,
    now_ms: i64,
) -> Result<BillingWorkspaceRecord> {
    let ws_id = personal_workspace_id(user_id);
    let clean_name = if display_name.trim().is_empty() {
        format!("User {} Workspace", user_id.0)
    } else {
        display_name.trim().to_string()
    };
    tx.execute(
        "INSERT OR IGNORE INTO billing_workspaces (
            workspace_id, owner_user_id, name, plan_tier, currency, credit_balance_micros,
            credit_limit_micros, invoiced_billing, extra_usage_enabled, pay_sub_with_credit,
            allow_training_models, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, 'free', 'USD', 0, 0, 0, 0, 0, 0, ?4, ?4)",
        params![ws_id, user_id.0 as i64, clean_name, now_ms],
    )
    .map_db()?;
    tx.execute(
        "INSERT OR IGNORE INTO billing_workspace_members (
            workspace_id, user_id, role, tags_json, status, joined_at_ms
         ) VALUES (?1, ?2, 'owner', '[]', 'active', ?3)",
        params![ws_id, user_id.0 as i64, now_ms],
    )
    .map_db()?;
    get_workspace_tx(tx, &ws_id)?
        .ok_or_else(|| TelegramError::Database("failed to load provisioned workspace".into()))
}

fn get_workspace_tx(tx: &Connection, workspace_id: &str) -> Result<Option<BillingWorkspaceRecord>> {
    let sql =
        format!("SELECT {WORKSPACE_SELECT_COLS} FROM billing_workspaces WHERE workspace_id = ?1");
    tx.query_row(&sql, params![workspace_id], workspace_from_row)
        .optional()
        .map_db()
}

fn get_member_tx(
    tx: &Connection,
    workspace_id: &str,
    user_id: UserId,
) -> Result<Option<BillingMemberRecord>> {
    tx.query_row(
        "SELECT workspace_id, user_id, role, tags_json, status, joined_at_ms
         FROM billing_workspace_members WHERE workspace_id = ?1 AND user_id = ?2",
        params![workspace_id, user_id.0 as i64],
        |row| {
            let tags_raw: String = row.get(3)?;
            Ok(BillingMemberRecord {
                workspace_id: row.get(0)?,
                user_id: UserId(row.get::<_, i64>(1)? as u64),
                role: row.get(2)?,
                tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
                status: row.get(4)?,
                joined_at_ms: row.get(5)?,
            })
        },
    )
    .optional()
    .map_db()
}

fn get_active_subscription_tx(
    tx: &Connection,
    workspace_id: &str,
    now_ms: i64,
) -> Result<Option<BillingSubscriptionInfo>> {
    let sql = format!(
        "SELECT {SUB_SELECT_COLS} FROM billing_subscriptions
         WHERE workspace_id = ?1
           AND (status = 'grace_retry' OR (status = 'active' AND current_period_end_ms > ?2))
         ORDER BY updated_at_ms DESC LIMIT 1"
    );
    tx.query_row(&sql, params![workspace_id, now_ms], subscription_from_row)
        .optional()
        .map_db()
}

fn sync_user_membership_tx(
    tx: &Transaction<'_>,
    user_id: UserId,
    is_active: bool,
    membership_type: &str,
    expires_at_ms: Option<i64>,
    now_ms: i64,
) -> Result<()> {
    let user_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE user_id = ?1)",
            params![user_id.0 as i64],
            |row| row.get(0),
        )
        .map_db()?;
    if !user_exists {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO user_memberships (user_id, is_active, membership_type, expires_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(user_id) DO UPDATE SET
             is_active = excluded.is_active,
             membership_type = excluded.membership_type,
             expires_at_ms = excluded.expires_at_ms,
             updated_at_ms = excluded.updated_at_ms",
        params![user_id.0 as i64, if is_active { 1i64 } else { 0i64 }, membership_type, expires_at_ms, now_ms],
    ).map_db()?;
    Ok(())
}

fn adjust_go_windows_tx(
    tx: &Transaction<'_>,
    workspace_id: &str,
    user_id: UserId,
    at_ms: i64,
    release_reserved_ppm: i64,
    add_used_ppm: i64,
) -> Result<()> {
    if release_reserved_ppm <= 0 && add_used_ppm <= 0 {
        return Ok(());
    }
    tx.execute(
        "UPDATE billing_go_allowance_windows
         SET reserved_ppm = MAX(0, reserved_ppm - ?1),
             used_ppm = used_ppm + ?2
         WHERE workspace_id = ?3 AND user_id = ?4
           AND window_start_ms <= ?5 AND window_end_ms > ?5",
        params![
            release_reserved_ppm.max(0),
            add_used_ppm.max(0),
            workspace_id,
            user_id.0 as i64,
            at_ms
        ],
    )
    .map_db()?;
    Ok(())
}

fn expire_stale_reservations_tx(
    tx: &Transaction<'_>,
    workspace_id: &str,
    now_ms: i64,
) -> Result<()> {
    let mut stmt = tx
        .prepare(
            "SELECT reservation_id, user_id, billing_source, reserved_allowance_ppm, created_at_ms
             FROM billing_usage_reservations
             WHERE workspace_id = ?1 AND state = 'reserved' AND expires_at_ms <= ?2",
        )
        .map_db()?;
    let stale: Vec<(String, i64, String, i64, i64)> = stmt
        .query_map(params![workspace_id, now_ms], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .map_db()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_db()?;
    drop(stmt);

    for (res_id, uid, source_str, reserved_ppm, created_at_ms) in stale {
        tx.execute(
            "UPDATE billing_usage_reservations SET state = 'expired', updated_at_ms = ?1 WHERE reservation_id = ?2",
            params![now_ms, res_id],
        ).map_db()?;
        if reserved_ppm > 0
            && BillingSource::from_str(&source_str)
                .ok()
                .and_then(go_source_to_plan)
                .is_some()
        {
            adjust_go_windows_tx(
                tx,
                workspace_id,
                UserId(uid as u64),
                created_at_ms,
                reserved_ppm,
                0,
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct GoWindowRow {
    window_start_ms: i64,
    window_end_ms: i64,
    used_ppm: i64,
    reserved_ppm: i64,
}

fn load_or_init_go_window_tx(
    tx: &Connection,
    workspace_id: &str,
    user_id: UserId,
    window_kind: &str,
    default_bounds: (i64, i64),
    now_ms: i64,
    create_if_missing: bool,
) -> Result<GoWindowRow> {
    let existing = if window_kind == "rolling" {
        tx.query_row(
            "SELECT window_start_ms, window_end_ms, used_ppm, reserved_ppm
             FROM billing_go_allowance_windows
             WHERE workspace_id = ?1 AND user_id = ?2 AND window_kind = 'rolling' AND window_end_ms > ?3
             ORDER BY window_start_ms DESC LIMIT 1",
            params![workspace_id, user_id.0 as i64, now_ms],
            |r| {
                Ok(GoWindowRow {
                    window_start_ms: r.get(0)?,
                    window_end_ms: r.get(1)?,
                    used_ppm: r.get(2)?,
                    reserved_ppm: r.get(3)?,
                })
            },
        ).optional().map_db()?
    } else {
        tx.query_row(
            "SELECT window_start_ms, window_end_ms, used_ppm, reserved_ppm
             FROM billing_go_allowance_windows
             WHERE workspace_id = ?1 AND user_id = ?2 AND window_kind = ?3 AND window_start_ms = ?4",
            params![workspace_id, user_id.0 as i64, window_kind, default_bounds.0],
            |r| {
                Ok(GoWindowRow {
                    window_start_ms: r.get(0)?,
                    window_end_ms: r.get(1)?,
                    used_ppm: r.get(2)?,
                    reserved_ppm: r.get(3)?,
                })
            },
        ).optional().map_db()?
    };

    if let Some(row) = existing {
        return Ok(row);
    }

    let (start_ms, end_ms) = default_bounds;
    if create_if_missing {
        tx.execute(
            "INSERT OR IGNORE INTO billing_go_allowance_windows (
                workspace_id, user_id, window_kind, window_start_ms, window_end_ms, used_ppm, reserved_ppm
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0)",
            params![workspace_id, user_id.0 as i64, window_kind, start_ms, end_ms],
        ).map_db()?;
    }
    Ok(GoWindowRow {
        window_start_ms: start_ms,
        window_end_ms: end_ms,
        used_ppm: 0,
        reserved_ppm: 0,
    })
}

fn load_budget_policies_tx(
    tx: &Connection,
    workspace_id: &str,
    only_enabled: bool,
) -> Result<Vec<(Option<String>, BudgetPolicy)>> {
    let sql = if only_enabled {
        format!(
            "SELECT {BUDGET_SELECT_COLS} FROM billing_budget_policies
             WHERE workspace_id = ?1 AND enabled = 1 ORDER BY created_at_ms ASC"
        )
    } else {
        format!(
            "SELECT {BUDGET_SELECT_COLS} FROM billing_budget_policies
             WHERE workspace_id = ?1 ORDER BY created_at_ms ASC"
        )
    };
    let mut stmt = tx.prepare_cached(&sql).map_db()?;
    let rows = stmt
        .query_map(params![workspace_id], budget_from_row)
        .map_db()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_db()?;
    Ok(rows)
}

struct BillableSpendItem {
    user_id: u64,
    is_service_account: bool,
    member_tags: Vec<String>,
    model_id: String,
    vendor: String,
    input_price_micros: i64,
    spend_micros: i64,
}

fn spend_item_matches_audience(policy: &BudgetPolicy, item: &BillableSpendItem) -> bool {
    let uid_str = item.user_id.to_string();
    match policy.audience_type {
        BudgetAudienceType::Workspace => true,
        BudgetAudienceType::AllMembers => !item.is_service_account,
        BudgetAudienceType::Tagged => {
            !item.is_service_account
                && policy.audience_targets.iter().any(|t| {
                    item.member_tags
                        .iter()
                        .any(|tag| tag.eq_ignore_ascii_case(t))
                })
        }
        BudgetAudienceType::Members => {
            !item.is_service_account && policy.audience_targets.iter().any(|t| t == &uid_str)
        }
        BudgetAudienceType::AllServiceAccounts => item.is_service_account,
        BudgetAudienceType::ServiceAccounts => {
            item.is_service_account && policy.audience_targets.iter().any(|t| t == &uid_str)
        }
    }
}

fn evaluate_workspace_budgets_tx(
    tx: &Connection,
    actor: &BudgetActorContext,
    now_ms: i64,
    pending_cost_micros: i64,
) -> Result<fabushi_subscription::budgets::BudgetEvaluation> {
    let named_policies = load_budget_policies_tx(tx, &actor.workspace_id, true)?;
    if named_policies.is_empty() {
        return Ok(fabushi_subscription::budgets::BudgetEvaluation {
            allowed: true,
            violation: None,
            summaries: Vec::new(),
        });
    }

    let (month_start_ms, month_end_ms) = month_window_bounds_utc(now_ms);

    // Load member roles/tags + service account API keys for accurate Combined audience matching.
    let mut member_map: std::collections::HashMap<u64, (bool, Vec<String>)> =
        std::collections::HashMap::new();
    {
        let mut stmt = tx
            .prepare_cached("SELECT user_id, role, tags_json FROM billing_workspace_members WHERE workspace_id = ?1")
            .map_db()?;
        let rows = stmt
            .query_map(params![actor.workspace_id], |row| {
                let uid = row.get::<_, i64>(0)? as u64;
                let role: String = row.get(1)?;
                let tags_raw: String = row.get(2)?;
                let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                Ok((uid, role.eq_ignore_ascii_case("service_account"), tags))
            })
            .map_db()?;
        for row in rows {
            let (uid, is_sa, tags) = row.map_db()?;
            member_map.insert(uid, (is_sa, tags));
        }
    }

    let mut service_key_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = tx.prepare_cached(
                "SELECT key_id FROM billing_api_keys WHERE workspace_id = ?1 AND account_kind = 'service_account'",
            ).map_db()?;
        let rows = stmt
            .query_map(params![actor.workspace_id], |r| r.get::<_, String>(0))
            .map_db()?;
        for row in rows {
            service_key_ids.insert(row.map_db()?);
        }
    }

    let mut spend_items: Vec<BillableSpendItem> = Vec::new();
    {
        let mut stmt = tx.prepare_cached(
                "SELECT user_id, api_key_id, provider_id, model_id, billing_source, list_cost_micros, charged_micros
                 FROM billing_usage_events
                 WHERE workspace_id = ?1 AND created_at_ms >= ?2 AND created_at_ms < ?3
                   AND (billing_source IN ('balance', 'credits', 'byok') OR charged_micros > 0)",
            ).map_db()?;
        let rows = stmt
            .query_map(
                params![actor.workspace_id, month_start_ms, month_end_ms],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .map_db()?;
        for row in rows {
            let (uid, key_id, provider_id, model_id, source, list_cost, charged) = row.map_db()?;
            let (member_sa, tags) = member_map.get(&uid).cloned().unwrap_or((false, Vec::new()));
            let is_sa = member_sa
                || key_id
                    .as_deref()
                    .is_some_and(|kid| service_key_ids.contains(kid));
            let catalog_entry = lookup_model(&model_id);
            let vendor = catalog_entry
                .as_ref()
                .map(|m| m.vendor.clone())
                .unwrap_or(provider_id);
            let input_price_micros = catalog_entry
                .as_ref()
                .map(|m| m.input_per_million_micros)
                .unwrap_or(0);
            let spend_micros = if source.eq_ignore_ascii_case("byok") {
                list_cost.max(0)
            } else {
                charged.max(0)
            };
            spend_items.push(BillableSpendItem {
                user_id: uid,
                is_service_account: is_sa,
                member_tags: tags,
                model_id,
                vendor,
                input_price_micros,
                spend_micros,
            });
        }
    }

    // Include active in-flight reservations so concurrent requests cannot race past budget caps.
    {
        let mut stmt = tx
            .prepare_cached(
                "SELECT user_id, model_id, reserved_micros
                 FROM billing_usage_reservations
                 WHERE workspace_id = ?1 AND state = 'reserved' AND expires_at_ms > ?2
                   AND billing_source IN ('balance', 'byok') AND reserved_micros > 0",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![actor.workspace_id, now_ms], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_db()?;
        for row in rows {
            let (uid, model_id, reserved_micros) = row.map_db()?;
            let (member_sa, tags) = member_map.get(&uid).cloned().unwrap_or((false, Vec::new()));
            let catalog_entry = lookup_model(&model_id);
            let vendor = catalog_entry
                .as_ref()
                .map(|m| m.vendor.clone())
                .unwrap_or_default();
            let input_price_micros = catalog_entry
                .as_ref()
                .map(|m| m.input_per_million_micros)
                .unwrap_or(0);
            spend_items.push(BillableSpendItem {
                user_id: uid,
                is_service_account: member_sa,
                member_tags: tags,
                model_id,
                vendor,
                input_price_micros,
                spend_micros: reserved_micros.max(0),
            });
        }
    }

    let policies: Vec<BudgetPolicy> = named_policies.iter().map(|(_, p)| p.clone()).collect();
    let name_map: std::collections::HashMap<String, Option<String>> = named_policies
        .into_iter()
        .map(|(n, p)| (p.policy_id, n))
        .collect();

    let mut eval = evaluate_budgets(
        &policies,
        actor,
        now_ms,
        pending_cost_micros,
        |policy: &BudgetPolicy, key: &BudgetSpendKey| {
            let mut sum: i64 = 0;
            for item in &spend_items {
                if let Some(target_uid) = key.actor_user_id {
                    if item.user_id != target_uid {
                        continue;
                    }
                } else if !spend_item_matches_audience(policy, item) {
                    continue;
                }
                if let Some(target_model) = key.model_id.as_deref() {
                    if !item.model_id.eq_ignore_ascii_case(target_model) {
                        continue;
                    }
                } else if !policy_matches_model(
                    policy,
                    &item.model_id,
                    &item.vendor,
                    item.input_price_micros,
                ) {
                    continue;
                }
                sum = sum.saturating_add(item.spend_micros);
            }
            sum
        },
    );

    for summary in &mut eval.summaries {
        if let Some(name) = name_map.get(&summary.policy_id) {
            summary.name = name.clone();
        }
    }
    Ok(eval)
}

#[allow(clippy::too_many_arguments)]
fn credit_workspace_tx(
    tx: &Transaction<'_>,
    workspace_id: &str,
    user_id: UserId,
    kind: &str,
    amount_micros: i64,
    fee_micros: i64,
    idempotency_key: Option<&str>,
    reference_id: Option<&str>,
    description: &str,
    now_ms: i64,
) -> Result<BillingCreditLedgerEntry> {
    if amount_micros <= 0 {
        return Err(TelegramError::Validation(
            "credit amount must be positive".into(),
        ));
    }

    if let Some(idem) = idempotency_key.map(str::trim).filter(|s| !s.is_empty())
        && let Some(existing) = tx.query_row(
                "SELECT entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                        balance_after_micros, idempotency_key, reference_id, description, created_at_ms
                 FROM billing_credit_ledger WHERE idempotency_key = ?1",
                params![idem],
                |r| {
                    Ok(BillingCreditLedgerEntry {
                        entry_id: r.get(0)?,
                        workspace_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        kind: r.get(3)?,
                        amount_micros: r.get(4)?,
                        fee_micros: r.get(5)?,
                        balance_after_micros: r.get(6)?,
                        idempotency_key: r.get(7)?,
                        reference_id: r.get(8)?,
                        description: r.get(9)?,
                        created_at_ms: r.get(10)?,
                    })
                },
            ).optional().map_db()?
    { return Ok(existing); }

    let ws = match get_workspace_tx(tx, workspace_id)? {
        Some(w) => w,
        None => ensure_personal_workspace_tx(tx, user_id, "", now_ms)?,
    };

    let new_balance = ws.credit_balance_micros.saturating_add(amount_micros);
    tx.execute(
        "UPDATE billing_workspaces SET credit_balance_micros = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
        params![new_balance, now_ms, ws.workspace_id],
    ).map_db()?;

    let entry_id = format!("led_{}", Uuid::new_v4().simple());
    let idem_clean = idempotency_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let ref_clean = reference_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    tx.execute(
        "INSERT INTO billing_credit_ledger (
            entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
            balance_after_micros, idempotency_key, reference_id, description, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            entry_id,
            ws.workspace_id,
            user_id.0 as i64,
            kind,
            amount_micros,
            fee_micros.max(0),
            new_balance,
            idem_clean,
            ref_clean,
            description,
            now_ms,
        ],
    )
    .map_db()?;

    let entry = BillingCreditLedgerEntry {
        entry_id,
        workspace_id: ws.workspace_id.clone(),
        user_id: user_id.0,
        kind: kind.to_string(),
        amount_micros,
        fee_micros: fee_micros.max(0),
        balance_after_micros: new_balance,
        idempotency_key: idem_clean,
        reference_id: ref_clean,
        description: description.to_string(),
        created_at_ms: now_ms,
    };

    // Immediately retry renewal if this workspace has a subscription in `grace_retry`.
    let grace_sub_id: Option<String> = tx
        .query_row(
            "SELECT sub_id FROM billing_subscriptions
             WHERE workspace_id = ?1 AND status = 'grace_retry'
             ORDER BY updated_at_ms DESC LIMIT 1",
            params![ws.workspace_id],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    if let Some(sub_id) = grace_sub_id {
        let _ = attempt_credit_renewal_tx(tx, &sub_id, now_ms, true)?;
    }

    Ok(entry)
}

#[allow(clippy::too_many_arguments)]
fn activate_subscription_tx(
    tx: &Transaction<'_>,
    workspace_id: &str,
    subscriber_user_id: UserId,
    plan_id: BillingPlanId,
    seat_count: u32,
    payment_rail: BillingPaymentRail,
    external_sub_id: Option<&str>,
    duration_ms: i64,
    is_time_pass: bool,
    now_ms: i64,
) -> Result<BillingSubscriptionInfo> {
    let min_seats = fabushi_subscription::catalog::plan_entry(plan_id).min_seats;
    let seats = seat_count.max(min_seats);
    let existing = get_active_subscription_tx(tx, workspace_id, now_ms)?;

    let (sub_id, period_start_ms, period_end_ms, created_at_ms, cancel_at_period_end, eff_rail) =
        match existing {
            Some(prev) if prev.plan_id == plan_id && prev.current_period_end_ms > now_ms => {
                // Preserve existing auto-renewal if extending a recurring subscription with a pass/redeem.
                let keep_cancel = if is_time_pass {
                    prev.cancel_at_period_end
                } else {
                    false
                };
                let keep_rail = if is_time_pass && !prev.cancel_at_period_end {
                    prev.payment_rail
                } else {
                    payment_rail
                };
                (
                    prev.sub_id,
                    prev.current_period_start_ms,
                    prev.current_period_end_ms.saturating_add(duration_ms),
                    prev.created_at_ms,
                    keep_cancel,
                    keep_rail,
                )
            }
            Some(prev) => (
                prev.sub_id,
                now_ms,
                now_ms.saturating_add(duration_ms),
                prev.created_at_ms,
                is_time_pass,
                payment_rail,
            ),
            None => (
                format!("sub_{}", Uuid::new_v4().simple()),
                now_ms,
                now_ms.saturating_add(duration_ms),
                now_ms,
                is_time_pass,
                payment_rail,
            ),
        };

    tx.execute(
        "INSERT INTO billing_subscriptions (
            sub_id, workspace_id, subscriber_user_id, plan_id, status, seat_count,
            payment_rail, external_sub_id, current_period_start_ms, current_period_end_ms,
            cancel_at_period_end, retry_attempt, next_retry_at_ms, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7, ?8, ?9, ?10, 0, NULL, ?11, ?12)
         ON CONFLICT(sub_id) DO UPDATE SET
             plan_id = excluded.plan_id,
             status = 'active',
             seat_count = excluded.seat_count,
             payment_rail = excluded.payment_rail,
             external_sub_id = COALESCE(excluded.external_sub_id, billing_subscriptions.external_sub_id),
             current_period_start_ms = excluded.current_period_start_ms,
             current_period_end_ms = excluded.current_period_end_ms,
             cancel_at_period_end = excluded.cancel_at_period_end,
             retry_attempt = 0,
             next_retry_at_ms = NULL,
             updated_at_ms = excluded.updated_at_ms",
        params![
            sub_id,
            workspace_id,
            subscriber_user_id.0 as i64,
            plan_id.as_str(),
            i64::from(seats),
            eff_rail.as_str(),
            external_sub_id,
            period_start_ms,
            period_end_ms,
            if cancel_at_period_end { 1i64 } else { 0i64 },
            created_at_ms,
            now_ms,
        ],
    ).map_db()?;

    if plan_id == BillingPlanId::GoTeam {
        tx.execute(
            "UPDATE billing_workspaces SET plan_tier = ?1, extra_usage_enabled = 1, updated_at_ms = ?2 WHERE workspace_id = ?3",
            params![plan_id.as_str(), now_ms, workspace_id],
        ).map_db()?;
    } else {
        tx.execute(
            "UPDATE billing_workspaces SET plan_tier = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
            params![plan_id.as_str(), now_ms, workspace_id],
        ).map_db()?;
    }

    sync_user_membership_tx(
        tx,
        subscriber_user_id,
        true,
        plan_id.as_str(),
        Some(period_end_ms),
        now_ms,
    )?;

    Ok(BillingSubscriptionInfo {
        sub_id,
        workspace_id: workspace_id.to_string(),
        subscriber_user_id: subscriber_user_id.0,
        plan_id,
        status: "active".to_string(),
        seat_count: seats,
        payment_rail: eff_rail,
        external_sub_id: external_sub_id.map(str::to_string),
        current_period_start_ms: period_start_ms,
        current_period_end_ms: period_end_ms,
        cancel_at_period_end,
        retry_attempt: 0,
        next_retry_at_ms: None,
        created_at_ms,
        updated_at_ms: now_ms,
    })
}

fn attempt_credit_renewal_tx(
    tx: &Transaction<'_>,
    sub_id: &str,
    now_ms: i64,
    skip_advance_on_insufficient: bool,
) -> Result<BillingRenewalOutcome> {
    let sql = format!("SELECT {SUB_SELECT_COLS} FROM billing_subscriptions WHERE sub_id = ?1");
    let mut sub = tx
        .query_row(&sql, params![sub_id], subscription_from_row)
        .optional()
        .map_db()?
        .ok_or_else(|| TelegramError::NotFound(format!("subscription `{sub_id}` not found")))?;

    let ws = get_workspace_tx(tx, &sub.workspace_id)?
        .ok_or_else(|| TelegramError::NotFound("workspace not found".into()))?;
    let price_micros = subscription_price_usd_micros(sub.plan_id, sub.seat_count)
        .map_err(|e| TelegramError::Validation(e.to_string()))?;

    if ws.credit_balance_micros >= price_micros {
        let new_balance = ws.credit_balance_micros - price_micros;
        let new_start = now_ms;
        let new_end = new_start.saturating_add(SUBSCRIPTION_PERIOD_MS);
        let entry_id = format!("led_{}", Uuid::new_v4().simple());
        let idem_key = format!("sub_renew:{}:{}", sub.sub_id, sub.current_period_end_ms);

        tx.execute(
            "UPDATE billing_workspaces
             SET credit_balance_micros = ?1, plan_tier = ?2, updated_at_ms = ?3
             WHERE workspace_id = ?4",
            params![new_balance, sub.plan_id.as_str(), now_ms, ws.workspace_id],
        )
        .map_db()?;
        tx.execute(
            "INSERT OR IGNORE INTO billing_credit_ledger (
                entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                balance_after_micros, idempotency_key, reference_id, description, created_at_ms
             ) VALUES (?1, ?2, ?3, 'sub_charge', ?4, 0, ?5, ?6, ?7, ?8, ?9)",
            params![
                entry_id,
                ws.workspace_id,
                sub.subscriber_user_id as i64,
                -price_micros,
                new_balance,
                idem_key,
                sub.sub_id,
                format!("Go renewal ({})", sub.plan_id.as_str()),
                now_ms,
            ],
        )
        .map_db()?;
        tx.execute(
            "UPDATE billing_subscriptions
             SET status = 'active', current_period_start_ms = ?1, current_period_end_ms = ?2,
                 retry_attempt = 0, next_retry_at_ms = NULL, updated_at_ms = ?3
             WHERE sub_id = ?4",
            params![new_start, new_end, now_ms, sub.sub_id],
        )
        .map_db()?;

        let inv_id = format!("inv_{}", Uuid::new_v4().simple());
        tx.execute(
            "INSERT INTO billing_invoices (
                invoice_id, workspace_id, order_id, entry_kind, rail, external_invoice_id,
                currency, subtotal_micros, fee_micros, total_micros, status, paid_at_ms, created_at_ms
             ) VALUES (?1, ?2, NULL, ?3, 'credit', NULL, 'USD', ?4, 0, ?4, 'paid', ?5, ?5)",
            params![
                inv_id,
                ws.workspace_id,
                format!("subscription:{}:{}", sub.plan_id.as_str(), sub.seat_count),
                price_micros,
                now_ms,
            ],
        ).map_db()?;

        sync_user_membership_tx(
            tx,
            UserId(sub.subscriber_user_id),
            true,
            sub.plan_id.as_str(),
            Some(new_end),
            now_ms,
        )?;

        sub.status = "active".to_string();
        sub.current_period_start_ms = new_start;
        sub.current_period_end_ms = new_end;
        sub.retry_attempt = 0;
        sub.next_retry_at_ms = None;
        sub.updated_at_ms = now_ms;

        let renewed_plan = sub.plan_id;
        return Ok(BillingRenewalOutcome {
            renewed: true,
            subscription: sub,
            workspace_plan_tier: renewed_plan,
            balance_after_micros: new_balance,
        });
    }

    if skip_advance_on_insufficient {
        return Ok(BillingRenewalOutcome {
            renewed: false,
            subscription: sub,
            workspace_plan_tier: ws.plan_tier,
            balance_after_micros: ws.credit_balance_micros,
        });
    }

    if let Some(delay_ms) = grace_retry_delay_ms(sub.retry_attempt) {
        let next_attempt = sub.retry_attempt.saturating_add(1);
        let next_retry_ms = now_ms.saturating_add(delay_ms);
        tx.execute(
            "UPDATE billing_subscriptions
             SET status = 'grace_retry', retry_attempt = ?1, next_retry_at_ms = ?2, updated_at_ms = ?3
             WHERE sub_id = ?4",
            params![i64::from(next_attempt), next_retry_ms, now_ms, sub.sub_id],
        ).map_db()?;
        sub.status = "grace_retry".to_string();
        sub.retry_attempt = next_attempt;
        sub.next_retry_at_ms = Some(next_retry_ms);
        sub.updated_at_ms = now_ms;
        Ok(BillingRenewalOutcome {
            renewed: false,
            subscription: sub,
            workspace_plan_tier: ws.plan_tier,
            balance_after_micros: ws.credit_balance_micros,
        })
    } else {
        let next_attempt = sub.retry_attempt.saturating_add(1);
        tx.execute(
            "UPDATE billing_subscriptions
             SET status = 'expired', retry_attempt = ?1, next_retry_at_ms = NULL, updated_at_ms = ?2
             WHERE sub_id = ?3",
            params![i64::from(next_attempt), now_ms, sub.sub_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE billing_workspaces SET plan_tier = 'free', updated_at_ms = ?1 WHERE workspace_id = ?2",
            params![now_ms, ws.workspace_id],
        ).map_db()?;
        sync_user_membership_tx(
            tx,
            UserId(sub.subscriber_user_id),
            false,
            "free",
            None,
            now_ms,
        )?;
        sub.status = "expired".to_string();
        sub.retry_attempt = next_attempt;
        sub.next_retry_at_ms = None;
        sub.updated_at_ms = now_ms;
        Ok(BillingRenewalOutcome {
            renewed: false,
            subscription: sub,
            workspace_plan_tier: BillingPlanId::Free,
            balance_after_micros: ws.credit_balance_micros,
        })
    }
}

impl ServerDatabase {
    /// Idempotently provisions a personal billing workspace (`ws_user_<uid>`) and owner membership row.
    /// Uses the lock-free WAL reader pool when the workspace already exists.
    pub fn billing_ensure_personal_workspace(
        &self,
        user_id: UserId,
        display_name: &str,
    ) -> Result<BillingWorkspaceRecord> {
        let ws_id = personal_workspace_id(user_id);
        if let Some(existing) = self
            .pool
            .with_reader(|conn| get_workspace_tx(conn, &ws_id))?
        {
            return Ok(existing);
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool
            .with_transaction(|tx| ensure_personal_workspace_tx(tx, user_id, display_name, now_ms))
    }

    pub fn billing_get_workspace(
        &self,
        workspace_id: &str,
    ) -> Result<Option<BillingWorkspaceRecord>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {WORKSPACE_SELECT_COLS} FROM billing_workspaces WHERE workspace_id = ?1"
            );
            conn.query_row(&sql, params![workspace_id], workspace_from_row)
                .optional()
                .map_db()
        })
    }

    pub fn billing_is_workspace_member(&self, workspace_id: &str, user_id: UserId) -> Result<bool> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM billing_workspace_members
                    WHERE workspace_id = ?1 AND user_id = ?2 AND status = 'active'
                 )",
                params![workspace_id, user_id.0 as i64],
                |r| r.get(0),
            )
            .map_db()
        })
    }

    pub fn billing_set_extra_usage(&self, workspace_id: &str, enabled: bool) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "UPDATE billing_workspaces SET extra_usage_enabled = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                    params![if enabled { 1i64 } else { 0i64 }, now_ms, workspace_id],
                ).map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn billing_set_auto_recharge(
        &self,
        workspace_id: &str,
        rule: &AutoRechargeRule,
    ) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let json = serde_json::to_string(rule)
            .map_err(|e| TelegramError::Validation(format!("invalid auto_recharge rule: {e}")))?;
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "UPDATE billing_workspaces SET auto_recharge_json = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                    params![json, now_ms, workspace_id],
                ).map_db()?;
            Ok(changed > 0)
        })
    }

    /// Disables auto-recharge after a failed automatic charge and records `disabled_reason`.
    pub fn billing_process_auto_recharge_failure(
        &self,
        workspace_id: &str,
        reason: &str,
    ) -> Result<Option<AutoRechargeRule>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let Some(ws) = get_workspace_tx(tx, workspace_id)? else { return Ok(None); };
            let mut rule = ws.auto_recharge.unwrap_or(AutoRechargeRule {
                enabled: false,
                trigger_usd_micros: 0,
                topup_usd_micros: 0,
                disabled_reason: None,
            });
            rule.enabled = false;
            rule.disabled_reason = Some(reason.to_string());
            let json = serde_json::to_string(&rule)
                .map_err(|e| TelegramError::Database(format!("serialize auto_recharge: {e}")))?;
            tx.execute(
                "UPDATE billing_workspaces SET auto_recharge_json = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                params![json, now_ms, workspace_id],
            ).map_db()?;
            Ok(Some(rule))
        })
    }

    pub fn billing_set_stripe_customer_id(
        &self,
        workspace_id: &str,
        customer_id: &str,
    ) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            tx.execute(
                "UPDATE billing_workspaces SET stripe_customer_id = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                params![customer_id, now_ms, workspace_id],
            ).map_db()?;
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn reserve_balance_tx(
    tx: &Transaction<'_>,
    ws: &BillingWorkspaceRecord,
    req: &ReserveQuotaRequest,
    actor: &BudgetActorContext,
    est_cost_micros: i64,
    is_extra_usage: bool,
    expires_at_ms: i64,
) -> std::result::Result<ReserveQuotaOutcome, BillingRejection> {
    if billing_source_counts_toward_budget("balance", is_extra_usage) {
        let eval = evaluate_workspace_budgets_tx(tx, actor, req.now_ms, est_cost_micros)
            .map_err(|e| BillingRejection::Database(e.to_string()))?;
        if let Some(v) = eval.violation {
            let delta = v.resets_at_ms.saturating_sub(req.now_ms).max(0);
            let retry_after = u64::try_from((delta + 999) / 1_000).unwrap_or(u64::MAX);
            return Err(BillingRejection::PolicyBudgetExceeded {
                policy_id: v.policy_id,
                resets_at: v.resets_at,
                resets_at_ms: v.resets_at_ms,
                retry_after_secs: retry_after,
            });
        }
    }

    if ws.invoiced_billing {
        let has_overdue: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM billing_invoices
                    WHERE workspace_id = ?1 AND status = 'open' AND due_at_ms IS NOT NULL AND due_at_ms < ?2
                 )",
                params![ws.workspace_id, req.now_ms],
                |r| r.get(0),
            ).map_err(|e| BillingRejection::Database(e.to_string()))?;
        if has_overdue {
            return Err(BillingRejection::InsufficientFunds {
                workspace_id: ws.workspace_id.clone(),
                available_micros: 0,
                required_micros: est_cost_micros,
            });
        }
    }

    let active_reserved: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(reserved_micros), 0)
             FROM billing_usage_reservations
             WHERE workspace_id = ?1 AND state = 'reserved'
               AND billing_source = 'balance' AND expires_at_ms > ?2",
            params![ws.workspace_id, req.now_ms],
            |r| r.get(0),
        )
        .map_err(|e| BillingRejection::Database(e.to_string()))?;

    let spending_cap = if ws.invoiced_billing {
        ws.credit_balance_micros
            .saturating_add(ws.credit_limit_micros)
    } else {
        ws.credit_balance_micros
    };
    let available = spending_cap.saturating_sub(active_reserved);
    if available <= 0 || available < est_cost_micros {
        return Err(BillingRejection::InsufficientFunds {
            workspace_id: ws.workspace_id.clone(),
            available_micros: available.max(0),
            required_micros: est_cost_micros,
        });
    }

    let res_id = format!("res_{}", Uuid::new_v4().simple());
    tx.execute(
        "INSERT INTO billing_usage_reservations (
            reservation_id, workspace_id, user_id, request_id, billing_source, model_id,
            reserved_micros, reserved_allowance_ppm, state, expires_at_ms, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, 'balance', ?5, ?6, 0, 'reserved', ?7, ?8, ?8)",
        params![
            res_id,
            ws.workspace_id,
            req.user_id.0 as i64,
            req.request_id,
            req.model_id,
            est_cost_micros,
            expires_at_ms,
            req.now_ms,
        ],
    ).map_err(|e| BillingRejection::Database(e.to_string()))?;

    Ok(ReserveQuotaOutcome {
        reservation_id: res_id,
        request_id: req.request_id.clone(),
        workspace_id: ws.workspace_id.clone(),
        billing_source: BillingSource::Balance,
        is_extra_usage,
        reserved_micros: est_cost_micros,
        reserved_allowance_ppm: 0,
        expires_at_ms,
        already_existed: false,
    })
}

impl ServerDatabase {
    /// Atomically reserves inference quota (`free`, `go`/`go-plus`/`go-team` with optional Extra Usage
    /// fallback to `balance`, `balance`, or `byok`) inside a SQLite `BEGIN IMMEDIATE` transaction.
    pub fn billing_reserve_inference_quota(
        &self,
        req: &ReserveQuotaRequest,
    ) -> std::result::Result<ReserveQuotaOutcome, BillingRejection> {
        let ttl_ms = if req.reservation_ttl_ms > 0 {
            req.reservation_ttl_ms
        } else {
            120_000
        };
        let expires_at_ms = req.now_ms.saturating_add(ttl_ms);

        let mut tx_outcome: Option<std::result::Result<ReserveQuotaOutcome, BillingRejection>> =
            None;
        let db_res = self.pool.with_transaction(|tx| {
            let outcome = reserve_quota_inner_tx(tx, req, expires_at_ms);
            tx_outcome = Some(outcome);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(BillingRejection::Database(e.to_string()));
        }
        tx_outcome.unwrap_or_else(|| Err(BillingRejection::Database("missing tx outcome".into())))
    }
}

fn reserve_quota_inner_tx(
    tx: &Transaction<'_>,
    req: &ReserveQuotaRequest,
    expires_at_ms: i64,
) -> std::result::Result<ReserveQuotaOutcome, BillingRejection> {
    // 1. Ensure workspace & expire stale reservations before checking caps.
    let ws = match get_workspace_tx(tx, &req.workspace_id)
        .map_err(|e| BillingRejection::Database(e.to_string()))?
    {
        Some(w) => w,
        None => ensure_personal_workspace_tx(tx, req.user_id, "", req.now_ms)
            .map_err(|e| BillingRejection::Database(e.to_string()))?,
    };
    expire_stale_reservations_tx(tx, &ws.workspace_id, req.now_ms)
        .map_err(|e| BillingRejection::Database(e.to_string()))?;

    // 2. Idempotent on `request_id`.
    if let Some(existing) = tx
        .query_row(
            "SELECT reservation_id, workspace_id, billing_source, reserved_micros,
                    reserved_allowance_ppm, expires_at_ms
             FROM billing_usage_reservations
             WHERE request_id = ?1 AND state IN ('reserved', 'captured')",
            params![req.request_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| BillingRejection::Database(e.to_string()))?
    {
        let src = BillingSource::from_str(&existing.2).unwrap_or(BillingSource::Balance);
        return Ok(ReserveQuotaOutcome {
            reservation_id: existing.0,
            request_id: req.request_id.clone(),
            workspace_id: existing.1,
            billing_source: src,
            is_extra_usage: src == BillingSource::Balance && ws.plan_tier.is_go_plan(),
            reserved_micros: existing.3,
            reserved_allowance_ppm: existing.4,
            expires_at_ms: existing.5,
            already_existed: true,
        });
    }

    reserve_quota_new_tx(tx, &ws, req, expires_at_ms)
}

fn reserve_quota_new_tx(
    tx: &Transaction<'_>,
    ws: &BillingWorkspaceRecord,
    req: &ReserveQuotaRequest,
    expires_at_ms: i64,
) -> std::result::Result<ReserveQuotaOutcome, BillingRejection> {
    let member = get_member_tx(tx, &ws.workspace_id, req.user_id)
        .map_err(|e| BillingRejection::Database(e.to_string()))?;
    let is_sa = req.is_service_account
        || member
            .as_ref()
            .is_some_and(|m| m.role.eq_ignore_ascii_case("service_account"));
    let member_tags = member.map(|m| m.tags).unwrap_or_default();

    let active_sub = get_active_subscription_tx(tx, &ws.workspace_id, req.now_ms)
        .map_err(|e| BillingRejection::Database(e.to_string()))?;
    let effective_plan = active_sub
        .as_ref()
        .map(|s| s.plan_id)
        .unwrap_or(ws.plan_tier);

    let catalog_entry = lookup_model(&req.model_id);
    let is_free_model = catalog_entry.as_ref().is_some_and(|m| m.is_free);
    let is_go_model = catalog_entry.as_ref().is_some_and(|m| m.included_in_go);
    let vendor = catalog_entry
        .as_ref()
        .map(|m| m.vendor.clone())
        .unwrap_or_else(|| req.provider_id.clone());
    let input_price_micros = req
        .custom_cost_override
        .as_ref()
        .map(|o| o.input_per_million_micros)
        .or_else(|| catalog_entry.as_ref().map(|m| m.input_per_million_micros))
        .unwrap_or(0);

    let effective_est_tokens = if !is_free_model
        && req.estimated_tokens.input == 0
        && req.estimated_tokens.output == 0
        && req.estimated_tokens.reasoning == 0
        && req.estimated_tokens.cache_read == 0
        && req.estimated_tokens.cache_write_5m == 0
        && req.estimated_tokens.cache_write_1h == 0
    {
        OpenCodeTokenBreakdown {
            input: 1_000,
            output: 500,
            ..Default::default()
        }
    } else {
        req.estimated_tokens
    };
    let (est_cost_micros, _) = calculate_token_cost_micros(
        &req.model_id,
        &effective_est_tokens,
        req.custom_cost_override.as_ref(),
    );

    let actor = BudgetActorContext {
        workspace_id: ws.workspace_id.clone(),
        user_id: req.user_id.0,
        is_service_account: is_sa,
        member_tags,
        model_id: req.model_id.clone(),
        vendor,
        input_price_per_million_micros: input_price_micros,
    };

    let candidate_source = match req.preferred_source {
        Some(BillingSource::Byok) => BillingSource::Byok,
        Some(BillingSource::Free) => BillingSource::Free,
        Some(BillingSource::Balance) => BillingSource::Balance,
        Some(src @ (BillingSource::Go | BillingSource::GoPlus | BillingSource::GoTeam)) => {
            if effective_plan.is_go_plan() && !(effective_plan == BillingPlanId::GoTeam && is_sa) {
                plan_to_go_source(effective_plan).unwrap_or(src)
            } else {
                return Err(BillingRejection::EntitlementRequired {
                    reason: "Active Fabushi Go subscription required for Go routing".to_string(),
                });
            }
        }
        None => {
            if is_free_model {
                BillingSource::Free
            } else if effective_plan.is_go_plan()
                && is_go_model
                && !(effective_plan == BillingPlanId::GoTeam && is_sa)
            {
                plan_to_go_source(effective_plan).unwrap_or(BillingSource::Balance)
            } else {
                BillingSource::Balance
            }
        }
    };

    match candidate_source {
        BillingSource::Free => {
            let (day_start, day_end) = utc_day_bounds_ms(req.now_ms);
            let used_reqs: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_events
                     WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
                       AND created_at_ms >= ?3 AND created_at_ms < ?4",
                    params![ws.workspace_id, req.user_id.0 as i64, day_start, day_end],
                    |r| r.get(0),
                )
                .map_err(|e| BillingRejection::Database(e.to_string()))?;
            let reserved_reqs: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_reservations
                     WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
                       AND state = 'reserved' AND expires_at_ms > ?3",
                    params![ws.workspace_id, req.user_id.0 as i64, req.now_ms],
                    |r| r.get(0),
                )
                .map_err(|e| BillingRejection::Database(e.to_string()))?;
            let used_tokens: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(input_tokens + output_tokens + reasoning_tokens), 0)
                     FROM billing_usage_events
                     WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
                       AND created_at_ms >= ?3 AND created_at_ms < ?4",
                    params![ws.workspace_id, req.user_id.0 as i64, day_start, day_end],
                    |r| r.get(0),
                )
                .map_err(|e| BillingRejection::Database(e.to_string()))?;

            if used_reqs.saturating_add(reserved_reqs) >= free_daily_request_limit()
                || used_tokens >= free_daily_token_limit()
            {
                let delta = day_end.saturating_sub(req.now_ms).max(0);
                let retry_after = u64::try_from((delta + 999) / 1_000).unwrap_or(3_600);
                return Err(BillingRejection::FreeLimitExceeded {
                    workspace_id: ws.workspace_id.clone(),
                    resets_at: format_rfc3339_utc(day_end),
                    resets_at_ms: day_end,
                    retry_after_secs: retry_after,
                });
            }

            let res_id = format!("res_{}", Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO billing_usage_reservations (
                    reservation_id, workspace_id, user_id, request_id, billing_source, model_id,
                    reserved_micros, reserved_allowance_ppm, state, expires_at_ms, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, 'free', ?5, 0, 0, 'reserved', ?6, ?7, ?7)",
                params![res_id, ws.workspace_id, req.user_id.0 as i64, req.request_id, req.model_id, expires_at_ms, req.now_ms],
            ).map_err(|e| BillingRejection::Database(e.to_string()))?;

            Ok(ReserveQuotaOutcome {
                reservation_id: res_id,
                request_id: req.request_id.clone(),
                workspace_id: ws.workspace_id.clone(),
                billing_source: BillingSource::Free,
                is_extra_usage: false,
                reserved_micros: 0,
                reserved_allowance_ppm: 0,
                expires_at_ms,
                already_existed: false,
            })
        }
        go_src @ (BillingSource::Go | BillingSource::GoPlus | BillingSource::GoTeam) => {
            let go_plan = go_source_to_plan(go_src).unwrap_or(effective_plan);
            let cap_micros = model_go_monthly_cap_micros(&req.model_id, go_plan)
                .unwrap_or_else(|| default_go_cap_micros(go_plan));
            let requested_ppm = compute_allowance_ppm(est_cost_micros, cap_micros);

            let (sub_start, sub_end) = active_sub
                .as_ref()
                .map(|s| (s.current_period_start_ms, s.current_period_end_ms))
                .unwrap_or((0, 0));
            let rolling = load_or_init_go_window_tx(
                tx,
                &ws.workspace_id,
                req.user_id,
                "rolling",
                rolling_window_bounds(req.now_ms),
                req.now_ms,
                true,
            )
            .map_err(|e| BillingRejection::Database(e.to_string()))?;
            let weekly = load_or_init_go_window_tx(
                tx,
                &ws.workspace_id,
                req.user_id,
                "weekly",
                weekly_window_bounds_utc(req.now_ms),
                req.now_ms,
                true,
            )
            .map_err(|e| BillingRejection::Database(e.to_string()))?;
            let monthly = load_or_init_go_window_tx(
                tx,
                &ws.workspace_id,
                req.user_id,
                "monthly",
                monthly_window_bounds(sub_start, sub_end, req.now_ms),
                req.now_ms,
                true,
            )
            .map_err(|e| BillingRejection::Database(e.to_string()))?;

            let eval = evaluate_go_windows(
                rolling.used_ppm.saturating_add(rolling.reserved_ppm),
                rolling.window_end_ms,
                weekly.used_ppm.saturating_add(weekly.reserved_ppm),
                weekly.window_end_ms,
                monthly.used_ppm.saturating_add(monthly.reserved_ppm),
                monthly.window_end_ms,
                requested_ppm,
                req.now_ms,
            );
            if eval.allowed {
                for (kind, win_start) in [
                    ("rolling", rolling.window_start_ms),
                    ("weekly", weekly.window_start_ms),
                    ("monthly", monthly.window_start_ms),
                ] {
                    tx.execute(
                        "UPDATE billing_go_allowance_windows
                         SET reserved_ppm = reserved_ppm + ?1
                         WHERE workspace_id = ?2 AND user_id = ?3 AND window_kind = ?4 AND window_start_ms = ?5",
                        params![requested_ppm, ws.workspace_id, req.user_id.0 as i64, kind, win_start],
                    ).map_err(|e| BillingRejection::Database(e.to_string()))?;
                }
                let res_id = format!("res_{}", Uuid::new_v4().simple());
                tx.execute(
                    "INSERT INTO billing_usage_reservations (
                        reservation_id, workspace_id, user_id, request_id, billing_source, model_id,
                        reserved_micros, reserved_allowance_ppm, state, expires_at_ms, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 'reserved', ?8, ?9, ?9)",
                    params![res_id, ws.workspace_id, req.user_id.0 as i64, req.request_id, go_src.as_str(), req.model_id, requested_ppm, expires_at_ms, req.now_ms],
                ).map_err(|e| BillingRejection::Database(e.to_string()))?;
                Ok(ReserveQuotaOutcome {
                    reservation_id: res_id,
                    request_id: req.request_id.clone(),
                    workspace_id: ws.workspace_id.clone(),
                    billing_source: go_src,
                    is_extra_usage: false,
                    reserved_micros: 0,
                    reserved_allowance_ppm: requested_ppm,
                    expires_at_ms,
                    already_existed: false,
                })
            } else if ws.extra_usage_enabled {
                reserve_balance_tx(tx, ws, req, &actor, est_cost_micros, true, expires_at_ms)
            } else {
                let resets_ms = eval.resets_at_ms.unwrap_or(rolling.window_end_ms);
                Err(BillingRejection::GoLimitExceeded {
                    workspace_id: ws.workspace_id.clone(),
                    workspace_name: ws.name.clone(),
                    limit_name: eval.limit_name.unwrap_or_else(|| "rolling".to_string()),
                    resets_at: format_rfc3339_utc(resets_ms),
                    resets_at_ms: resets_ms,
                    retry_after_secs: eval.retry_after_secs.unwrap_or(60),
                })
            }
        }
        BillingSource::Balance => {
            reserve_balance_tx(tx, ws, req, &actor, est_cost_micros, false, expires_at_ms)
        }
        BillingSource::Byok => {
            if est_cost_micros > 0 {
                let eval = evaluate_workspace_budgets_tx(tx, &actor, req.now_ms, est_cost_micros)
                    .map_err(|e| BillingRejection::Database(e.to_string()))?;
                if let Some(v) = eval.violation {
                    let delta = v.resets_at_ms.saturating_sub(req.now_ms).max(0);
                    let retry_after = u64::try_from((delta + 999) / 1_000).unwrap_or(u64::MAX);
                    return Err(BillingRejection::PolicyBudgetExceeded {
                        policy_id: v.policy_id,
                        resets_at: v.resets_at,
                        resets_at_ms: v.resets_at_ms,
                        retry_after_secs: retry_after,
                    });
                }
            }
            let res_id = format!("res_{}", Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO billing_usage_reservations (
                    reservation_id, workspace_id, user_id, request_id, billing_source, model_id,
                    reserved_micros, reserved_allowance_ppm, state, expires_at_ms, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, 'byok', ?5, ?6, 0, 'reserved', ?7, ?8, ?8)",
                params![res_id, ws.workspace_id, req.user_id.0 as i64, req.request_id, req.model_id, est_cost_micros, expires_at_ms, req.now_ms],
            ).map_err(|e| BillingRejection::Database(e.to_string()))?;
            Ok(ReserveQuotaOutcome {
                reservation_id: res_id,
                request_id: req.request_id.clone(),
                workspace_id: ws.workspace_id.clone(),
                billing_source: BillingSource::Byok,
                is_extra_usage: false,
                reserved_micros: est_cost_micros,
                reserved_allowance_ppm: 0,
                expires_at_ms,
                already_existed: false,
            })
        }
    }
}

/// Normalized caller category recorded on `billing_usage_events.caller_kind`.
pub fn normalize_caller_kind(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bot_im" | "bot" | "im" => "bot_im",
        "feed" | "community" => "feed",
        "workflow" | "cron" | "automation" => "workflow",
        "moderation_publish" => "moderation_publish",
        "moderation_report" => "moderation_report",
        _ => "gateway",
    }
}

/// Summary of subscription transitions performed during a single sweeper pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BillingSubscriptionSweepOutcome {
    pub renewed_workspaces: Vec<String>,
    pub grace_retry_workspaces: Vec<String>,
    pub expired_workspaces: Vec<String>,
    pub downgraded_canceled_workspaces: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn capture_loaded_reservation_tx(
    tx: &Transaction<'_>,
    req: &CaptureUsageRequest,
    res_id: String,
    ws_id: String,
    uid: u64,
    src_str: String,
    res_model_id: String,
    res_ppm: i64,
    state: String,
    res_created_ms: i64,
    upstream_cost_micros_override: Option<i64>,
    caller_kind: &str,
) -> Result<CaptureUsageOutcome> {
    let billing_source = BillingSource::from_str(&src_str).unwrap_or(BillingSource::Balance);
    let effective_model = if req.model_id.trim().is_empty() {
        res_model_id
    } else {
        req.model_id.clone()
    };
    let (list_cost_micros, estimated) = calculate_token_cost_micros(
        &effective_model,
        &req.tokens,
        req.custom_cost_override.as_ref(),
    );
    let effective_upstream_cost_micros = match upstream_cost_micros_override {
        Some(cost) => cost.max(0),
        None if billing_source == BillingSource::Byok => 0,
        None => list_cost_micros.max(0),
    };
    let norm_caller_kind = normalize_caller_kind(caller_kind);

    let ws = get_workspace_tx(tx, &ws_id)?
        .ok_or_else(|| TelegramError::NotFound("billing workspace not found".into()))?;

    let mut charged_micros: i64 = 0;
    let mut allowance_ppm: i64 = 0;
    let mut balance_after_micros = ws.credit_balance_micros;
    let mut auto_recharge_triggered = false;

    match billing_source {
        BillingSource::Free => {}
        BillingSource::Byok => {}
        go_src @ (BillingSource::Go | BillingSource::GoPlus | BillingSource::GoTeam) => {
            let plan = go_source_to_plan(go_src).unwrap_or(BillingPlanId::Go);
            let cap_micros = model_go_monthly_cap_micros(&effective_model, plan)
                .unwrap_or_else(|| default_go_cap_micros(plan));
            allowance_ppm = compute_allowance_ppm(list_cost_micros, cap_micros);
            let release_ppm = if state == "reserved" { res_ppm } else { 0 };
            adjust_go_windows_tx(
                tx,
                &ws_id,
                UserId(uid),
                res_created_ms,
                release_ppm,
                allowance_ppm,
            )?;
        }
        BillingSource::Balance => {
            let (actual_charged, new_bal) =
                clamp_non_negative_debit(ws.credit_balance_micros, list_cost_micros);
            charged_micros = actual_charged;
            balance_after_micros = new_bal;

            tx.execute(
                "UPDATE billing_workspaces SET credit_balance_micros = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                params![new_bal, req.now_ms, ws_id],
            )
            .map_db()?;

            let ledger_id = format!("led_{}", Uuid::new_v4().simple());
            let idem_key = format!("usage:{}", req.provider_response_id);
            tx.execute(
                "INSERT OR IGNORE INTO billing_credit_ledger (
                    entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                    balance_after_micros, idempotency_key, reference_id, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'usage_debit', ?4, 0, ?5, ?6, ?7, ?8, ?9)",
                params![
                    ledger_id,
                    ws_id,
                    uid as i64,
                    -actual_charged,
                    new_bal,
                    idem_key,
                    res_id,
                    format!("Inference usage ({effective_model})"),
                    req.now_ms,
                ],
            )
            .map_db()?;

            if let Some(rule) = &ws.auto_recharge
                && rule.enabled
                && new_bal <= rule.trigger_usd_micros
            {
                auto_recharge_triggered = true;
            }
        }
    }

    tx.execute(
        "UPDATE billing_usage_reservations
         SET state = 'captured', provider_response_id = ?1, updated_at_ms = ?2
         WHERE reservation_id = ?3",
        params![req.provider_response_id, req.now_ms, res_id],
    )
    .map_db()?;

    let event_id = format!("evt_{res_id}");
    tx.execute(
        "INSERT INTO billing_usage_events (
            event_id, workspace_id, user_id, api_key_id, session_id, provider_id, model_id,
            billing_source, input_tokens, output_tokens, reasoning_tokens, cache_read_tokens,
            cache_write_5m_tokens, cache_write_1h_tokens, list_cost_micros, charged_micros,
            allowance_ppm, upstream_cost_micros, caller_kind, ttft_ms, duration_ms, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
        params![
            event_id,
            ws_id,
            uid as i64,
            req.api_key_id,
            req.session_id,
            req.provider_id,
            effective_model,
            billing_source.as_str(),
            req.tokens.input as i64,
            req.tokens.output as i64,
            req.tokens.reasoning as i64,
            req.tokens.cache_read as i64,
            req.tokens.cache_write_5m as i64,
            req.tokens.cache_write_1h as i64,
            list_cost_micros,
            charged_micros,
            allowance_ppm,
            effective_upstream_cost_micros,
            norm_caller_kind,
            req.ttft_ms,
            req.duration_ms,
            req.now_ms,
        ],
    )
    .map_db()?;

    let envelope = UsageCostEnvelope {
        cost: charged_micros as f64 / MICROS_PER_USD as f64,
        opencode: OpenCodeUsageDetail {
            billing_source: billing_source.as_str().to_string(),
            list_cost: list_cost_micros as f64 / MICROS_PER_USD as f64,
            estimated,
            allowance: if allowance_ppm > 0 {
                Some(allowance_ppm as f64 / 1_000_000.0)
            } else {
                None
            },
            tokens: req.tokens,
        },
    };

    Ok(CaptureUsageOutcome {
        event_id,
        reservation_id: res_id,
        billing_source,
        list_cost_micros,
        charged_micros,
        allowance_ppm,
        balance_after_micros,
        auto_recharge_triggered,
        deduplicated: false,
        envelope,
    })
}

impl ServerDatabase {
    /// Atomically captures actual inference usage against a reservation inside `BEGIN IMMEDIATE`.
    ///
    /// - Strictly idempotent on `provider_response_id` (zero double-charging on retries).
    /// - Releases `reserved_ppm` and commits `used_ppm` on Go 3-window trackers.
    /// - Clamps credit balance debits via `clamp_non_negative_debit` so balance NEVER goes negative.
    /// - Checks `auto_recharge_json` threshold and returns `UsageCostEnvelope`.
    pub fn billing_capture_inference_usage(
        &self,
        req: &CaptureUsageRequest,
    ) -> Result<CaptureUsageOutcome> {
        self.billing_capture_inference_usage_with_meta(req, None, "gateway")
    }

    /// Captures inference usage with explicit `upstream_cost_micros` (for margin accounting)
    /// and `caller_kind` (`"gateway" | "bot_im" | "feed" | "workflow"`).
    pub fn billing_capture_inference_usage_with_meta(
        &self,
        req: &CaptureUsageRequest,
        upstream_cost_micros: Option<i64>,
        caller_kind: &str,
    ) -> Result<CaptureUsageOutcome> {
        self.pool.with_transaction(|tx| {
            // 1. Idempotency check on `provider_response_id`.
            if let Some((res_id, ws_id, src_str)) = tx
                .query_row(
                    "SELECT reservation_id, workspace_id, billing_source
                     FROM billing_usage_reservations
                     WHERE provider_response_id = ?1 AND state = 'captured'",
                    params![req.provider_response_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()
                .map_db()?
            {
                return load_captured_outcome_tx(tx, &res_id, &ws_id, &src_str, req);
            }

            // 2. Load reservation by reservation_id or request_id.
            let res_row = tx
                .query_row(
                    "SELECT reservation_id, workspace_id, user_id, billing_source, model_id,
                            reserved_allowance_ppm, state, created_at_ms
                     FROM billing_usage_reservations
                     WHERE reservation_id = ?1 OR request_id = ?1",
                    params![req.reservation_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? as u64,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()
                .map_db()?
                .ok_or_else(|| {
                    TelegramError::NotFound(format!(
                        "usage reservation `{}` not found",
                        req.reservation_id
                    ))
                })?;

            let (res_id, ws_id, uid, src_str, res_model_id, res_ppm, state, res_created_ms) =
                res_row;
            if state == "captured" {
                return load_captured_outcome_tx(tx, &res_id, &ws_id, &src_str, req);
            }

            capture_loaded_reservation_tx(
                tx,
                req,
                res_id,
                ws_id,
                uid,
                src_str,
                res_model_id,
                res_ppm,
                state,
                res_created_ms,
                upstream_cost_micros,
                caller_kind,
            )
        })
    }

    /// Settles partial streaming output fairly on mid-stream client disconnect.
    ///
    /// - If `provider_response_id` was already captured or the reservation is no longer `'reserved'`,
    ///   returns `Ok(None)` without double-charging or failing.
    /// - If `req.tokens.output == 0 && req.tokens.reasoning == 0`, releases the reservation cleanly
    ///   and returns `Ok(None)`.
    /// - Otherwise atomically captures the estimated partial usage with `upstream_cost_micros` and
    ///   `caller_kind`, marking the reservation `'captured'`.
    pub fn billing_capture_partial_stream_usage(
        &self,
        req: &CaptureUsageRequest,
        upstream_cost_micros: Option<i64>,
        caller_kind: &str,
    ) -> Result<Option<CaptureUsageOutcome>> {
        self.pool.with_transaction(|tx| {
            let already_captured: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM billing_usage_reservations
                        WHERE provider_response_id = ?1 AND state = 'captured'
                     )",
                    params![req.provider_response_id],
                    |r| r.get(0),
                )
                .map_db()?;
            if already_captured {
                return Ok(None);
            }

            let res_row = tx
                .query_row(
                    "SELECT reservation_id, workspace_id, user_id, billing_source, model_id,
                            reserved_allowance_ppm, state, created_at_ms
                     FROM billing_usage_reservations
                     WHERE reservation_id = ?1 OR request_id = ?1",
                    params![req.reservation_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? as u64,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()
                .map_db()?;

            let Some((res_id, ws_id, uid, src_str, res_model_id, res_ppm, state, res_created_ms)) =
                res_row
            else {
                return Ok(None);
            };
            if state != "reserved" {
                return Ok(None);
            }

            if req.tokens.output == 0 && req.tokens.reasoning == 0 {
                tx.execute(
                    "UPDATE billing_usage_reservations SET state = 'released', updated_at_ms = ?1 WHERE reservation_id = ?2",
                    params![req.now_ms, res_id],
                )
                .map_db()?;
                if res_ppm > 0
                    && BillingSource::from_str(&src_str)
                        .ok()
                        .and_then(go_source_to_plan)
                        .is_some()
                {
                    adjust_go_windows_tx(tx, &ws_id, UserId(uid), res_created_ms, res_ppm, 0)?;
                }
                return Ok(None);
            }

            let outcome = capture_loaded_reservation_tx(
                tx,
                req,
                res_id,
                ws_id,
                uid,
                src_str,
                res_model_id,
                res_ppm,
                state,
                res_created_ms,
                upstream_cost_micros,
                caller_kind,
            )?;
            Ok(Some(outcome))
        })
    }

    /// Atomically releases a `'reserved'` quota hold (`reserved -> released`) and frees Go `reserved_ppm`.
    pub fn billing_release_reservation(&self, reservation_id_or_request_id: &str) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let row = tx.query_row(
                    "SELECT reservation_id, workspace_id, user_id, billing_source,
                            reserved_allowance_ppm, created_at_ms
                     FROM billing_usage_reservations
                     WHERE (reservation_id = ?1 OR request_id = ?1) AND state = 'reserved'",
                    params![reservation_id_or_request_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)? as u64,
                            r.get::<_, String>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                        ))
                    },
                ).optional().map_db()?;

            let Some((res_id, ws_id, uid, src_str, res_ppm, created_at_ms)) = row else { return Ok(false); };
            tx.execute(
                "UPDATE billing_usage_reservations SET state = 'released', updated_at_ms = ?1 WHERE reservation_id = ?2",
                params![now_ms, res_id],
            ).map_db()?;
            if res_ppm > 0
                && BillingSource::from_str(&src_str).ok().and_then(go_source_to_plan).is_some()
            { adjust_go_windows_tx(tx, &ws_id, UserId(uid), created_at_ms, res_ppm, 0)?; }
            Ok(true)
        })
    }

    /// Expires all stale `'reserved'` usage reservations across ALL workspaces whose
    /// `expires_at_ms <= now_ms` and frees any associated Go `reserved_ppm`.
    pub fn billing_expire_all_stale_reservations(&self, now_ms: i64) -> Result<usize> {
        self.pool.with_transaction(|tx| {
            let mut stmt = tx
                .prepare(
                    "SELECT reservation_id, workspace_id, user_id, billing_source,
                            reserved_allowance_ppm, created_at_ms
                     FROM billing_usage_reservations
                     WHERE state = 'reserved' AND expires_at_ms <= ?1",
                )
                .map_db()?;
            let stale: Vec<(String, String, i64, String, i64, i64)> = stmt
                .query_map(params![now_ms], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            let count = stale.len();
            for (res_id, ws_id, uid, source_str, reserved_ppm, created_at_ms) in stale {
                tx.execute(
                    "UPDATE billing_usage_reservations SET state = 'expired', updated_at_ms = ?1 WHERE reservation_id = ?2",
                    params![now_ms, res_id],
                )
                .map_db()?;
                if reserved_ppm > 0
                    && BillingSource::from_str(&source_str)
                        .ok()
                        .and_then(go_source_to_plan)
                        .is_some()
                {
                    adjust_go_windows_tx(
                        tx,
                        &ws_id,
                        UserId(uid as u64),
                        created_at_ms,
                        reserved_ppm,
                        0,
                    )?;
                }
            }
            Ok(count)
        })
    }

    /// Scans all due `billing_subscriptions` and executes:
    /// 1. Period-end downgrades for `cancel_at_period_end = 1` or non-auto-renewing expired passes.
    /// 2. Credit-funded renewals (`+1d / +3d / +7d` grace retries or final expiration to `free`).
    pub fn billing_sweep_due_subscriptions(
        &self,
        now_ms: i64,
    ) -> Result<BillingSubscriptionSweepOutcome> {
        self.pool.with_transaction(|tx| {
            let mut outcome = BillingSubscriptionSweepOutcome::default();

            // 1. Downgrade subscriptions marked `cancel_at_period_end = 1` once period ended.
            let mut stmt = tx
                .prepare(
                    "SELECT sub_id, workspace_id, subscriber_user_id
                     FROM billing_subscriptions
                     WHERE status IN ('active', 'grace_retry')
                       AND cancel_at_period_end = 1
                       AND current_period_end_ms <= ?1",
                )
                .map_db()?;
            let canceled_due: Vec<(String, String, i64)> = stmt
                .query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            for (sub_id, ws_id, uid) in canceled_due {
                tx.execute(
                    "UPDATE billing_subscriptions
                     SET status = 'expired', next_retry_at_ms = NULL, updated_at_ms = ?1
                     WHERE sub_id = ?2",
                    params![now_ms, sub_id],
                )
                .map_db()?;
                if get_active_subscription_tx(tx, &ws_id, now_ms)?.is_none() {
                    tx.execute(
                        "UPDATE billing_workspaces SET plan_tier = 'free', updated_at_ms = ?1 WHERE workspace_id = ?2",
                        params![now_ms, ws_id],
                    )
                    .map_db()?;
                    sync_user_membership_tx(tx, UserId(uid as u64), false, "free", None, now_ms)?;
                }
                outcome.downgraded_canceled_workspaces.push(ws_id);
            }

            // 2. Process due credit-funded renewals (`pay_with_credit`, active or grace_retry).
            let mut stmt = tx
                .prepare(
                    "SELECT sub_id
                     FROM billing_subscriptions
                     WHERE payment_rail = 'credit'
                       AND cancel_at_period_end = 0
                       AND (
                           (status = 'active' AND current_period_end_ms <= ?1)
                           OR (status = 'grace_retry' AND COALESCE(next_retry_at_ms, current_period_end_ms) <= ?1)
                       )",
                )
                .map_db()?;
            let credit_due: Vec<String> = stmt
                .query_map(params![now_ms], |r| r.get(0))
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            for sub_id in credit_due {
                let res = attempt_credit_renewal_tx(tx, &sub_id, now_ms, false)?;
                let ws_id = res.subscription.workspace_id.clone();
                if res.renewed {
                    outcome.renewed_workspaces.push(ws_id);
                } else if res.subscription.status == "grace_retry" {
                    outcome.grace_retry_workspaces.push(ws_id);
                } else {
                    outcome.expired_workspaces.push(ws_id);
                }
            }

            // 3. Expire non-auto-renewing one-time rail subscriptions past period end.
            let mut stmt = tx
                .prepare(
                    "SELECT sub_id, workspace_id, subscriber_user_id
                     FROM billing_subscriptions
                     WHERE payment_rail IN ('alipay', 'wechat', 'redeem')
                       AND status = 'active'
                       AND current_period_end_ms <= ?1",
                )
                .map_db()?;
            let non_renew_due: Vec<(String, String, i64)> = stmt
                .query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            for (sub_id, ws_id, uid) in non_renew_due {
                tx.execute(
                    "UPDATE billing_subscriptions
                     SET status = 'expired', next_retry_at_ms = NULL, updated_at_ms = ?1
                     WHERE sub_id = ?2",
                    params![now_ms, sub_id],
                )
                .map_db()?;
                if get_active_subscription_tx(tx, &ws_id, now_ms)?.is_none() {
                    tx.execute(
                        "UPDATE billing_workspaces SET plan_tier = 'free', updated_at_ms = ?1 WHERE workspace_id = ?2",
                        params![now_ms, ws_id],
                    )
                    .map_db()?;
                    sync_user_membership_tx(tx, UserId(uid as u64), false, "free", None, now_ms)?;
                }
                outcome.expired_workspaces.push(ws_id);
            }

            Ok(outcome)
        })
    }
}

fn load_captured_outcome_tx(
    tx: &Transaction<'_>,
    res_id: &str,
    ws_id: &str,
    src_str: &str,
    req: &CaptureUsageRequest,
) -> Result<CaptureUsageOutcome> {
    let billing_source = BillingSource::from_str(src_str).unwrap_or(BillingSource::Balance);
    let balance_after_micros: i64 = tx
        .query_row(
            "SELECT credit_balance_micros FROM billing_workspaces WHERE workspace_id = ?1",
            params![ws_id],
            |r| r.get(0),
        )
        .optional()
        .map_db()?
        .unwrap_or(0);

    let expected_event_id = format!("evt_{res_id}");
    let event = tx
        .query_row(
            "SELECT event_id, input_tokens, output_tokens, reasoning_tokens, cache_read_tokens,
                    cache_write_5m_tokens, cache_write_1h_tokens, list_cost_micros,
                    charged_micros, allowance_ppm
             FROM billing_usage_events
             WHERE event_id = ?1",
            params![expected_event_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    OpenCodeTokenBreakdown {
                        input: r.get::<_, i64>(1)?.max(0) as u64,
                        output: r.get::<_, i64>(2)?.max(0) as u64,
                        reasoning: r.get::<_, i64>(3)?.max(0) as u64,
                        cache_read: r.get::<_, i64>(4)?.max(0) as u64,
                        cache_write_5m: r.get::<_, i64>(5)?.max(0) as u64,
                        cache_write_1h: r.get::<_, i64>(6)?.max(0) as u64,
                    },
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            },
        )
        .optional()
        .map_db()?;

    let (event_id, tokens, list_cost_micros, charged_micros, allowance_ppm) =
        event.unwrap_or_else(|| {
            let (cost, _) = calculate_token_cost_micros(
                &req.model_id,
                &req.tokens,
                req.custom_cost_override.as_ref(),
            );
            (
                format!("evt_dedup_{res_id}"),
                req.tokens,
                cost,
                if billing_source == BillingSource::Balance {
                    cost
                } else {
                    0
                },
                0,
            )
        });

    let envelope = UsageCostEnvelope {
        cost: charged_micros as f64 / MICROS_PER_USD as f64,
        opencode: OpenCodeUsageDetail {
            billing_source: billing_source.as_str().to_string(),
            list_cost: list_cost_micros as f64 / MICROS_PER_USD as f64,
            estimated: false,
            allowance: if allowance_ppm > 0 {
                Some(allowance_ppm as f64 / 1_000_000.0)
            } else {
                None
            },
            tokens,
        },
    };

    Ok(CaptureUsageOutcome {
        event_id,
        reservation_id: res_id.to_string(),
        billing_source,
        list_cost_micros,
        charged_micros,
        allowance_ppm,
        balance_after_micros,
        auto_recharge_triggered: false,
        deduplicated: true,
        envelope,
    })
}

impl ServerDatabase {
    /// Atomically credits a workspace's prepaid balance (idempotent on `idempotency_key`)
    /// and immediately retries renewal if the workspace has a subscription in `grace_retry`.
    #[allow(clippy::too_many_arguments)]
    pub fn billing_credit_workspace(
        &self,
        workspace_id: &str,
        user_id: UserId,
        kind: &str,
        amount_micros: i64,
        fee_micros: i64,
        idempotency_key: Option<&str>,
        reference_id: Option<&str>,
        description: &str,
    ) -> Result<BillingCreditLedgerEntry> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            credit_workspace_tx(
                tx,
                workspace_id,
                user_id,
                kind,
                amount_micros,
                fee_micros,
                idempotency_key,
                reference_id,
                description,
                now_ms,
            )
        })
    }

    /// Pays for a Go / Go Plus / Go Team subscription directly from workspace prepaid credits.
    pub fn billing_pay_subscription_with_credit(
        &self,
        workspace_id: &str,
        user_id: UserId,
        plan_id: BillingPlanId,
        seat_count: u32,
        now_ms: i64,
    ) -> Result<(BillingSubscriptionInfo, i64)> {
        if !plan_id.is_go_plan() {
            return Err(TelegramError::Validation(
                "pay-with-credit requires a Go subscription plan (go, go_plus, or go_team)".into(),
            ));
        }
        let price_micros = subscription_price_usd_micros(plan_id, seat_count)
            .map_err(|e| TelegramError::Validation(e.to_string()))?;

        self.pool.with_transaction(|tx| {
            let ws = match get_workspace_tx(tx, workspace_id)? {
                Some(w) => w,
                None => ensure_personal_workspace_tx(tx, user_id, "", now_ms)?,
            };
            if ws.invoiced_billing {
                return Err(TelegramError::Validation(
                    "pay-with-credit is unavailable for invoiced billing workspaces".into(),
                ));
            }
            if ws.credit_balance_micros < price_micros {
                return Err(TelegramError::Validation(format!(
                    "insufficient_funds: available={} required={}",
                    ws.credit_balance_micros, price_micros
                )));
            }

            let new_balance = ws.credit_balance_micros - price_micros;
            tx.execute(
                "UPDATE billing_workspaces
                 SET credit_balance_micros = ?1, pay_sub_with_credit = 1, updated_at_ms = ?2
                 WHERE workspace_id = ?3",
                params![new_balance, now_ms, ws.workspace_id],
            ).map_db()?;

            let sub = activate_subscription_tx(
                tx,
                &ws.workspace_id,
                user_id,
                plan_id,
                seat_count,
                BillingPaymentRail::Credit,
                None,
                SUBSCRIPTION_PERIOD_MS,
                false,
                now_ms,
            )?;

            let ledger_id = format!("led_{}", Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO billing_credit_ledger (
                    entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                    balance_after_micros, idempotency_key, reference_id, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'sub_charge', ?4, 0, ?5, ?6, ?7, ?8, ?9)",
                params![
                    ledger_id,
                    ws.workspace_id,
                    user_id.0 as i64,
                    -price_micros,
                    new_balance,
                    format!("sub_pay:{}:{now_ms}", sub.sub_id),
                    sub.sub_id,
                    format!("Go subscription ({})", plan_id.as_str()),
                    now_ms,
                ],
            ).map_db()?;

            let inv_id = format!("inv_{}", Uuid::new_v4().simple());
            tx.execute(
                "INSERT INTO billing_invoices (
                    invoice_id, workspace_id, order_id, entry_kind, rail, external_invoice_id,
                    currency, subtotal_micros, fee_micros, total_micros, status, paid_at_ms, created_at_ms
                 ) VALUES (?1, ?2, NULL, ?3, 'credit', NULL, 'USD', ?4, 0, ?4, 'paid', ?5, ?5)",
                params![
                    inv_id,
                    ws.workspace_id,
                    format!("subscription:{}:{seat_count}", plan_id.as_str()),
                    price_micros,
                    now_ms,
                ],
            ).map_db()?;

            Ok((sub, new_balance))
        })
    }

    /// Purchases a non-auto-renewing 30/90/365-day Go / Go Plus / Go Team time pass using prepaid credits.
    #[allow(clippy::too_many_arguments)]
    pub fn billing_purchase_duration_pass_with_credit(
        &self,
        workspace_id: &str,
        user_id: UserId,
        plan_id: BillingPlanId,
        seat_count: u32,
        duration_days: u32,
        price_usd_micros: i64,
        now_ms: i64,
    ) -> Result<(BillingSubscriptionInfo, String, i64)> {
        if !plan_id.is_go_plan() {
            return Err(TelegramError::Validation(
                "Time-pass purchase requires a Go subscription plan (go, go_plus, or go_team)".into(),
            ));
        }
        if duration_days == 0 || price_usd_micros <= 0 {
            return Err(TelegramError::Validation(
                "Time-pass requires positive duration_days and price".into(),
            ));
        }
        let duration_ms = i64::from(duration_days).saturating_mul(DAY_MS);

        self.pool.with_transaction(|tx| {
            let ws = match get_workspace_tx(tx, workspace_id)? {
                Some(w) => w,
                None => ensure_personal_workspace_tx(tx, user_id, "", now_ms)?,
            };
            if ws.invoiced_billing {
                return Err(TelegramError::Validation(
                    "Credit time-pass purchase is unavailable for invoiced billing workspaces"
                        .into(),
                ));
            }
            if ws.credit_balance_micros < price_usd_micros {
                return Err(TelegramError::Validation(format!(
                    "insufficient_funds: available={} required={}",
                    ws.credit_balance_micros, price_usd_micros
                )));
            }

            let new_balance = ws.credit_balance_micros - price_usd_micros;
            tx.execute(
                "UPDATE billing_workspaces
                 SET credit_balance_micros = ?1, updated_at_ms = ?2
                 WHERE workspace_id = ?3",
                params![new_balance, now_ms, ws.workspace_id],
            )
            .map_db()?;

            let sub = activate_subscription_tx(
                tx,
                &ws.workspace_id,
                user_id,
                plan_id,
                seat_count,
                BillingPaymentRail::Credit,
                None,
                duration_ms,
                true,
                now_ms,
            )?;

            let inv_id = format!("inv_{}", Uuid::new_v4().simple());
            let ledger_id = format!("led_{}", Uuid::new_v4().simple());
            let entry_kind = format!("subscription:{}:{seat_count}:{duration_days}d", plan_id.as_str());
            tx.execute(
                "INSERT INTO billing_credit_ledger (
                    entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                    balance_after_micros, idempotency_key, reference_id, description, created_at_ms
                 ) VALUES (?1, ?2, ?3, 'sub_charge', ?4, 0, ?5, ?6, ?7, ?8, ?9)",
                params![
                    ledger_id,
                    ws.workspace_id,
                    user_id.0 as i64,
                    -price_usd_micros,
                    new_balance,
                    format!("pass_pay:{inv_id}"),
                    sub.sub_id,
                    format!("{} {}d pass", plan_id.as_str(), duration_days),
                    now_ms,
                ],
            )
            .map_db()?;

            tx.execute(
                "INSERT INTO billing_invoices (
                    invoice_id, workspace_id, order_id, entry_kind, rail, external_invoice_id,
                    currency, subtotal_micros, fee_micros, total_micros, credited_usd_micros,
                    duration_days, status, paid_at_ms, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, 'credit', NULL, 'USD', ?5, 0, ?5, NULL, ?6, 'paid', ?7, ?7)",
                params![
                    inv_id,
                    ws.workspace_id,
                    format!("ord_credit_{}", Uuid::new_v4().simple()),
                    entry_kind,
                    price_usd_micros,
                    i64::from(duration_days),
                    now_ms,
                ],
            )
            .map_db()?;

            Ok((sub, inv_id, new_balance))
        })
    }

    /// Executes one renewal attempt on a credit-funded subscription using `+1d / +3d / +7d` grace retries.
    pub fn billing_attempt_credit_renewal(
        &self,
        sub_id: &str,
        now_ms: i64,
    ) -> Result<BillingRenewalOutcome> {
        self.pool
            .with_transaction(|tx| attempt_credit_renewal_tx(tx, sub_id, now_ms, false))
    }

    /// Cancels an active workspace subscription (at period end or immediately).
    pub fn billing_cancel_subscription(
        &self,
        workspace_id: &str,
        immediate: bool,
        now_ms: i64,
    ) -> Result<Option<BillingSubscriptionInfo>> {
        self.pool.with_transaction(|tx| {
            let Some(mut sub) = get_active_subscription_tx(tx, workspace_id, now_ms)? else { return Ok(None); };
            if immediate {
                tx.execute(
                    "UPDATE billing_subscriptions
                     SET status = 'canceled', cancel_at_period_end = 1, next_retry_at_ms = NULL, updated_at_ms = ?1
                     WHERE sub_id = ?2",
                    params![now_ms, sub.sub_id],
                ).map_db()?;
                tx.execute(
                    "UPDATE billing_workspaces SET plan_tier = 'free', updated_at_ms = ?1 WHERE workspace_id = ?2",
                    params![now_ms, workspace_id],
                ).map_db()?;
                sync_user_membership_tx(tx, UserId(sub.subscriber_user_id), false, "free", None, now_ms)?;
                sub.status = "canceled".to_string();
                sub.cancel_at_period_end = true;
                sub.next_retry_at_ms = None;
            } else {
                tx.execute(
                    "UPDATE billing_subscriptions
                     SET cancel_at_period_end = 1, updated_at_ms = ?1
                     WHERE sub_id = ?2",
                    params![now_ms, sub.sub_id],
                ).map_db()?;
                sub.cancel_at_period_end = true;
            }
            sub.updated_at_ms = now_ms;
            Ok(Some(sub))
        })
    }

    /// Atomically records `(provider, event_id)` in `billing_webhook_events`.
    /// Returns `Ok(true)` if fresh (first time seen) or `Ok(false)` if replayed/duplicate.
    pub fn billing_record_webhook_event_once(
        &self,
        provider: &str,
        event_id: &str,
        payload_sha256: &str,
    ) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "INSERT OR IGNORE INTO billing_webhook_events (provider, event_id, payload_sha256, processed_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![provider, event_id, payload_sha256, now_ms],
                ).map_db()?;
            Ok(changed > 0)
        })
    }
}

pub fn parse_subscription_entry_kind(entry_kind: &str) -> Option<(BillingPlanId, u32, Option<u32>)> {
    let trimmed = entry_kind.trim();
    if let Some(rest) = trimmed.strip_prefix("subscription:") {
        let mut parts = rest.split(':');
        let plan_str = parts.next()?;
        let plan = BillingPlanId::from_str(plan_str).ok()?;
        let seats = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1)
            .max(1);
        let duration_days = parts.next().and_then(|raw| {
            raw.trim()
                .strip_suffix('d')
                .or_else(|| raw.trim().strip_suffix('D'))
                .unwrap_or(raw.trim())
                .parse::<u32>()
                .ok()
                .filter(|&d| d > 0)
        });
        return Some((plan, seats, duration_days));
    }
    None
}

fn parse_redeem_credit_micros(plan_type: &str) -> Option<i64> {
    let lower = plan_type.trim().to_ascii_lowercase();
    if let Some(raw) = lower.strip_prefix("credits:") {
        return raw.trim().parse::<i64>().ok().filter(|&v| v > 0);
    }
    if let Some(raw) = lower.strip_prefix("credits_usd:") {
        return raw
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .and_then(|usd| usd.checked_mul(MICROS_PER_USD));
    }
    None
}

fn map_redeem_plan_id(plan_type: &str) -> BillingPlanId {
    match plan_type.trim().to_ascii_lowercase().as_str() {
        "go_plus" | "go-plus" | "pro" | "yearly" => BillingPlanId::GoPlus,
        "go_team" | "go-team" | "team" => BillingPlanId::GoTeam,
        _ => BillingPlanId::Go,
    }
}

impl ServerDatabase {
    pub fn billing_create_invoice(&self, invoice: &BillingInvoice) -> Result<()> {
        self.pool.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO billing_invoices (
                    invoice_id, workspace_id, order_id, entry_kind, rail, external_invoice_id,
                    currency, subtotal_micros, fee_micros, total_micros, credited_usd_micros,
                    duration_days, status, pdf_url, receipt_url, due_at_ms, paid_at_ms,
                    created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    invoice.invoice_id,
                    invoice.workspace_id,
                    invoice.order_id,
                    invoice.entry_kind,
                    invoice.rail.as_str(),
                    invoice.external_invoice_id,
                    invoice.currency,
                    invoice.subtotal_micros,
                    invoice.fee_micros,
                    invoice.total_micros,
                    invoice.credited_usd_micros,
                    invoice.duration_days.map(i64::from),
                    invoice.status,
                    invoice.pdf_url,
                    invoice.receipt_url,
                    invoice.due_at_ms,
                    invoice.paid_at_ms,
                    invoice.created_at_ms,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn billing_get_invoice_by_order_id(
        &self,
        order_id: &str,
    ) -> Result<Option<BillingInvoice>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {INVOICE_SELECT_COLS} FROM billing_invoices
                 WHERE order_id = ?1 OR invoice_id = ?1 LIMIT 1"
            );
            conn.query_row(&sql, params![order_id], invoice_from_row)
                .optional()
                .map_db()
        })
    }

    pub fn billing_mark_invoice_failed(&self, invoice_id: &str) -> Result<bool> {
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "UPDATE billing_invoices SET status = 'failed' WHERE invoice_id = ?1 AND status = 'open'",
                    params![invoice_id],
                ).map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn billing_mark_invoice_expired(&self, invoice_id: &str, now_ms: i64) -> Result<bool> {
        self.pool.with_transaction(|tx| {
            let changed = tx
                .execute(
                    "UPDATE billing_invoices
                     SET status = 'expired'
                     WHERE invoice_id = ?1 AND status = 'open'
                       AND due_at_ms IS NOT NULL AND due_at_ms <= ?2",
                    params![invoice_id, now_ms],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn billing_list_invoices(
        &self,
        workspace_id: &str,
        limit: usize,
    ) -> Result<Vec<BillingInvoice>> {
        let cap = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {INVOICE_SELECT_COLS} FROM billing_invoices
                 WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT ?2"
            );
            let mut stmt = conn.prepare_cached(&sql).map_db()?;
            let rows = stmt
                .query_map(params![workspace_id, cap], invoice_from_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }

    /// Idempotently marks an invoice `'paid'` and fulfills either a subscription activation/extension
    /// or a prepaid credit ledger top-up (also syncing `user_memberships` for unified parity).
    pub fn billing_fulfill_invoice_atomic(
        &self,
        invoice_id: &str,
        external_id: Option<&str>,
        rail: BillingPaymentRail,
        now_ms: i64,
    ) -> Result<BillingInvoice> {
        self.pool
            .with_transaction(|tx| fulfill_invoice_tx(tx, invoice_id, external_id, rail, now_ms))
    }

    /// Atomically records `(provider, event_id)` in `billing_webhook_events` AND fulfills the
    /// referenced invoice in ONE SQLite transaction. If fulfillment fails transiently, the webhook
    /// dedup row rolls back so payment provider retries succeed without losing customer purchases.
    /// Returns `Ok((true, fulfilled_invoice))` on fresh fulfillment or `Ok((false, existing_invoice))`
    /// when `event_id` was already processed.
    #[allow(clippy::too_many_arguments)]
    pub fn billing_record_webhook_and_fulfill_invoice_atomic(
        &self,
        provider: &str,
        event_id: &str,
        payload_sha256: &str,
        invoice_ref: &str,
        external_id: Option<&str>,
        rail: BillingPaymentRail,
        now_ms: i64,
    ) -> Result<(bool, BillingInvoice)> {
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "INSERT OR IGNORE INTO billing_webhook_events (provider, event_id, payload_sha256, processed_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![provider, event_id, payload_sha256, now_ms],
                ).map_db()?;
            if changed == 0 {
                let sql = format!(
                    "SELECT {INVOICE_SELECT_COLS} FROM billing_invoices
                     WHERE invoice_id = ?1 OR order_id = ?1 LIMIT 1"
                );
                let existing = tx.query_row(&sql, params![invoice_ref], invoice_from_row).optional().map_db()?
                    .ok_or_else(|| {
                        TelegramError::NotFound(format!("billing invoice `{invoice_ref}` not found"))
                    })?;
                return Ok((false, existing));
            }
            let fulfilled = fulfill_invoice_tx(tx, invoice_ref, external_id, rail, now_ms)?;
            Ok((true, fulfilled))
        })
    }

    /// Atomically records an IAP receipt event, inserts the billing invoice, and fulfills it in
    /// ONE SQLite transaction so transient errors never burn an IAP transaction ID.
    pub fn billing_record_iap_and_fulfill_atomic(
        &self,
        provider_tag: &str,
        tx_id: &str,
        payload_sha256: &str,
        invoice: &BillingInvoice,
        now_ms: i64,
    ) -> Result<(bool, Option<BillingInvoice>)> {
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "INSERT OR IGNORE INTO billing_webhook_events (provider, event_id, payload_sha256, processed_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![provider_tag, tx_id, payload_sha256, now_ms],
                ).map_db()?;
            if changed == 0 { return Ok((false, None)); }
            tx.execute(
                "INSERT INTO billing_invoices (
                    invoice_id, workspace_id, order_id, entry_kind, rail, external_invoice_id,
                    currency, subtotal_micros, fee_micros, total_micros, credited_usd_micros,
                    duration_days, status, pdf_url, receipt_url, due_at_ms, paid_at_ms,
                    created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    invoice.invoice_id,
                    invoice.workspace_id,
                    invoice.order_id,
                    invoice.entry_kind,
                    invoice.rail.as_str(),
                    invoice.external_invoice_id,
                    invoice.currency,
                    invoice.subtotal_micros,
                    invoice.fee_micros,
                    invoice.total_micros,
                    invoice.credited_usd_micros,
                    invoice.duration_days.map(i64::from),
                    invoice.status,
                    invoice.pdf_url,
                    invoice.receipt_url,
                    invoice.due_at_ms,
                    invoice.paid_at_ms,
                    invoice.created_at_ms,
                ],
            ).map_db()?;
            let fulfilled =
                fulfill_invoice_tx(tx, &invoice.invoice_id, Some(tx_id), invoice.rail, now_ms)?;
            Ok((true, Some(fulfilled)))
        })
    }
}

fn fulfill_invoice_tx(
    tx: &Transaction<'_>,
    invoice_id: &str,
    external_id: Option<&str>,
    rail: BillingPaymentRail,
    now_ms: i64,
) -> Result<BillingInvoice> {
    let sql = format!(
        "SELECT {INVOICE_SELECT_COLS} FROM billing_invoices
         WHERE invoice_id = ?1 OR order_id = ?1 LIMIT 1"
    );
    let mut inv = tx
        .query_row(&sql, params![invoice_id], invoice_from_row)
        .optional()
        .map_db()?
        .ok_or_else(|| {
            TelegramError::NotFound(format!("billing invoice `{invoice_id}` not found"))
        })?;

    if inv.status == "paid" {
        return Ok(inv);
    }

    let ws = get_workspace_tx(tx, &inv.workspace_id)?
        .ok_or_else(|| TelegramError::NotFound("workspace not found for invoice".into()))?;
    let owner_uid = ws.owner_user_id;

    tx.execute(
        "UPDATE billing_invoices
         SET status = 'paid',
             rail = ?1,
             external_invoice_id = COALESCE(?2, external_invoice_id),
             paid_at_ms = ?3
         WHERE invoice_id = ?4",
        params![rail.as_str(), external_id, now_ms, inv.invoice_id],
    )
    .map_db()?;
    inv.status = "paid".to_string();
    inv.rail = rail;
    if let Some(ext) = external_id {
        inv.external_invoice_id = Some(ext.to_string());
    }
    inv.paid_at_ms = Some(now_ms);

    if let Some(order_id) = inv.order_id.as_deref() {
        let _ = tx.execute(
            "UPDATE orders SET status = 'PAID', updated_at_ms = ?1 WHERE order_id = ?2",
            params![now_ms, order_id],
        );
        let trade_no = external_id.unwrap_or(order_id);
        let amount_str = format!("{:.2}", inv.total_micros as f64 / MICROS_PER_USD as f64);
        let _ = tx.execute(
            "INSERT INTO payment_receipts (order_id, provider, provider_trade_no, amount, received_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(order_id) DO NOTHING",
            params![order_id, rail.as_str(), trade_no, amount_str, now_ms],
        );
    }

    if let Some((plan_id, seat_count, parsed_days)) = parse_subscription_entry_kind(&inv.entry_kind) {
        let explicit_duration_days = inv.duration_days.filter(|&d| d > 0).or(parsed_days);
        let duration_days = explicit_duration_days
            .map(i64::from)
            .unwrap_or(SUBSCRIPTION_PERIOD_DAYS);
        let duration_ms = duration_days.saturating_mul(DAY_MS);
        let is_time_pass = explicit_duration_days.is_some()
            || matches!(
                rail,
                BillingPaymentRail::Alipay
                    | BillingPaymentRail::Wechat
                    | BillingPaymentRail::Redeem
            );
        activate_subscription_tx(
            tx,
            &inv.workspace_id,
            owner_uid,
            plan_id,
            seat_count,
            rail,
            external_id,
            duration_ms,
            is_time_pass,
            now_ms,
        )?;
    } else {
        let lower_kind = inv.entry_kind.to_ascii_lowercase();
        if lower_kind.contains("top-up")
            || lower_kind.contains("topup")
            || lower_kind.contains("credit")
        {
            let credit_usd_micros = inv
                .credited_usd_micros
                .filter(|&v| v > 0)
                .unwrap_or(inv.subtotal_micros);
            let fee_usd_micros = if inv.currency.eq_ignore_ascii_case("USD") {
                inv.fee_micros
            } else {
                0
            };
            credit_workspace_tx(
                tx,
                &inv.workspace_id,
                owner_uid,
                "topup",
                credit_usd_micros,
                fee_usd_micros,
                Some(&format!("invoice:{}", inv.invoice_id)),
                Some(&inv.invoice_id),
                &inv.entry_kind,
                now_ms,
            )?;
        }
    }

    Ok(inv)
}

impl ServerDatabase {
    /// Atomically redeems a promo/gift code from `redeem_codes` via `redeem_claims` PK barrier.
    /// Grants prepaid credits when `plan_type` starts with `credits:` / `credits_usd:`,
    /// otherwise activates/extends a Go subscription and syncs `user_memberships`.
    pub fn billing_redeem_code_atomic(
        &self,
        user_id: UserId,
        username: &str,
        code: &str,
    ) -> Result<RedeemCodeResponse> {
        let trimmed_code = code.trim().to_uppercase();
        if trimmed_code.len() < 8
            || trimmed_code.len() > 64
            || !trimmed_code
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(TelegramError::Validation(
                "Invalid redeem code format".into(),
            ));
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let claim_res = tx.execute(
                "INSERT INTO redeem_claims (code, user_id, username, claimed_at_ms) VALUES (?1, ?2, ?3, ?4)",
                params![trimmed_code, user_id.0 as i64, username, now_ms],
            );
            if claim_res.is_err() {
                return Err(TelegramError::Validation(
                    "Redeem code does not exist or has already been claimed".into(),
                ));
            }

            let row: Option<(i64, String, i64)> = tx.query_row(
                    "SELECT days, plan_type, used FROM redeem_codes WHERE code = ?1",
                    params![trimmed_code],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).optional().map_db()?;
            let (days, plan_type, used) = match row {
                Some(r) => r,
                None => { return Err(TelegramError::NotFound("Redeem code does not exist".into(),)); }
            };
            if used != 0 { return Err(TelegramError::Validation("Redeem code has already been used".into(),)); }

            tx.execute(
                "UPDATE redeem_codes SET used = 1, used_by_user_id = ?1, used_at_ms = ?2
                 WHERE code = ?3 AND used = 0",
                params![user_id.0 as i64, now_ms, trimmed_code],
            ).map_db()?;

            let ws = ensure_personal_workspace_tx(tx, user_id, username, now_ms)?;
            if let Some(credit_micros) = parse_redeem_credit_micros(&plan_type) {
                let entry = credit_workspace_tx(
                    tx,
                    &ws.workspace_id,
                    user_id,
                    "promo_grant",
                    credit_micros,
                    0,
                    Some(&format!("redeem:{trimmed_code}")),
                    Some(&trimmed_code),
                    &format!("Promo credit redeem ({trimmed_code})"),
                    now_ms,
                )?;
                let refreshed_ws = get_workspace_tx(tx, &ws.workspace_id)?.unwrap_or(ws);
                return Ok(RedeemCodeResponse {
                    ok: true,
                    code: trimmed_code,
                    granted_plan: None,
                    granted_days: 0,
                    granted_credit_micros: entry.amount_micros,
                    expires_at_ms: None,
                    new_credit_balance_micros: refreshed_ws.credit_balance_micros,
                });
            }

            let plan_id = map_redeem_plan_id(&plan_type);
            let duration_ms = days.max(1).saturating_mul(DAY_MS);
            let sub = activate_subscription_tx(
                tx,
                &ws.workspace_id,
                user_id,
                plan_id,
                1,
                BillingPaymentRail::Redeem,
                Some(&trimmed_code),
                duration_ms,
                true,
                now_ms,
            )?;

            Ok(RedeemCodeResponse {
                ok: true,
                code: trimmed_code,
                granted_plan: Some(plan_id),
                granted_days: days.max(1) as u32,
                granted_credit_micros: 0,
                expires_at_ms: Some(sub.current_period_end_ms),
                new_credit_balance_micros: ws.credit_balance_micros,
            })
        })
    }

    pub fn billing_list_budget_policies(&self, workspace_id: &str) -> Result<Vec<BudgetPolicy>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {BUDGET_SELECT_COLS} FROM billing_budget_policies
                 WHERE workspace_id = ?1 ORDER BY created_at_ms ASC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![workspace_id], budget_from_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows.into_iter().map(|(_, p)| p).collect())
        })
    }

    pub fn billing_create_budget_policy(
        &self,
        workspace_id: &str,
        input: &CreateBudgetPolicyInput,
    ) -> Result<BudgetPolicy> {
        if input.monthly_limit_micros <= 0 {
            return Err(TelegramError::Validation(
                "monthly_limit_micros must be positive".into(),
            ));
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let policy_id = format!("bpol_{}", Uuid::new_v4().simple());
        let targets_json =
            serde_json::to_string(&input.audience_targets).unwrap_or_else(|_| "[]".into());
        let models_json = serde_json::to_string(&input.models).unwrap_or_else(|_| "[]".into());
        let vendors_json = serde_json::to_string(&input.vendors).unwrap_or_else(|_| "[]".into());

        self.pool.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO billing_budget_policies (
                    policy_id, workspace_id, name, audience_type, audience_targets_json,
                    scope, per, coverage, models_json, vendors_json, input_price_floor_micros,
                    monthly_limit_micros, enabled, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    policy_id,
                    workspace_id,
                    input.name,
                    audience_type_to_str(input.audience_type),
                    targets_json,
                    budget_scope_to_str(input.scope),
                    budget_per_to_str(input.per),
                    budget_coverage_to_str(input.coverage),
                    models_json,
                    vendors_json,
                    input.input_price_floor_micros,
                    input.monthly_limit_micros,
                    if input.enabled { 1i64 } else { 0i64 },
                    now_ms,
                ],
            )
            .map_db()?;

            Ok(BudgetPolicy {
                policy_id,
                workspace_id: workspace_id.to_string(),
                audience_type: input.audience_type,
                audience_targets: input.audience_targets.clone(),
                scope: input.scope,
                per: input.per,
                coverage: input.coverage,
                models: input.models.clone(),
                vendors: input.vendors.clone(),
                input_price_floor_micros: input.input_price_floor_micros,
                monthly_limit_micros: input.monthly_limit_micros,
                enabled: input.enabled,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
        })
    }

    pub fn billing_update_budget_policy(
        &self,
        workspace_id: &str,
        policy_id: &str,
        patch: &UpdateBudgetPolicyInput,
    ) -> Result<Option<BudgetPolicy>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let sql = format!(
                "SELECT {BUDGET_SELECT_COLS} FROM billing_budget_policies
                 WHERE workspace_id = ?1 AND policy_id = ?2"
            );
            let Some((mut cur_name, mut policy)) = tx
                .query_row(&sql, params![workspace_id, policy_id], budget_from_row)
                .optional()
                .map_db()?
            else {
                return Ok(None);
            };

            if let Some(ref name_opt) = patch.name {
                cur_name = name_opt.clone();
            }
            if let Some(v) = patch.audience_type {
                policy.audience_type = v;
            }
            if let Some(ref v) = patch.audience_targets {
                policy.audience_targets = v.clone();
            }
            if let Some(v) = patch.scope {
                policy.scope = v;
            }
            if let Some(v) = patch.per {
                policy.per = v;
            }
            if let Some(v) = patch.coverage {
                policy.coverage = v;
            }
            if let Some(ref v) = patch.models {
                policy.models = v.clone();
            }
            if let Some(ref v) = patch.vendors {
                policy.vendors = v.clone();
            }
            if let Some(v) = patch.input_price_floor_micros {
                policy.input_price_floor_micros = v;
            }
            if let Some(v) = patch.monthly_limit_micros {
                if v <= 0 {
                    return Err(TelegramError::Validation(
                        "monthly_limit_micros must be positive".into(),
                    ));
                }
                policy.monthly_limit_micros = v;
            }
            if let Some(v) = patch.enabled {
                policy.enabled = v;
            }
            policy.updated_at_ms = now_ms;

            tx.execute(
                "UPDATE billing_budget_policies
                 SET name = ?1, audience_type = ?2, audience_targets_json = ?3,
                     scope = ?4, per = ?5, coverage = ?6, models_json = ?7, vendors_json = ?8,
                     input_price_floor_micros = ?9, monthly_limit_micros = ?10, enabled = ?11,
                     updated_at_ms = ?12
                 WHERE workspace_id = ?13 AND policy_id = ?14",
                params![
                    cur_name,
                    audience_type_to_str(policy.audience_type),
                    serde_json::to_string(&policy.audience_targets).unwrap_or_else(|_| "[]".into()),
                    budget_scope_to_str(policy.scope),
                    budget_per_to_str(policy.per),
                    budget_coverage_to_str(policy.coverage),
                    serde_json::to_string(&policy.models).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&policy.vendors).unwrap_or_else(|_| "[]".into()),
                    policy.input_price_floor_micros,
                    policy.monthly_limit_micros,
                    if policy.enabled { 1i64 } else { 0i64 },
                    now_ms,
                    workspace_id,
                    policy_id,
                ],
            )
            .map_db()?;

            Ok(Some(policy))
        })
    }

    pub fn billing_delete_budget_policy(
        &self,
        workspace_id: &str,
        policy_id: &str,
    ) -> Result<bool> {
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "DELETE FROM billing_budget_policies WHERE workspace_id = ?1 AND policy_id = ?2",
                    params![workspace_id, policy_id],
                ).map_db()?;
            Ok(changed > 0)
        })
    }
}

impl ServerDatabase {
    pub fn billing_list_api_keys(&self, workspace_id: &str) -> Result<Vec<ScopedApiKey>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {API_KEY_SELECT_COLS} FROM billing_api_keys
                 WHERE workspace_id = ?1 ORDER BY created_at_ms DESC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![workspace_id], api_key_from_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }

    /// Generates and persists a scoped workspace API key (`fb_sk_*`), returning `secret_once` ONCE.
    pub fn billing_create_api_key(&self, input: &CreateApiKeyInput) -> Result<ScopedApiKey> {
        let name = input.name.trim();
        if name.is_empty() || name.len() > 128 {
            return Err(TelegramError::Validation(
                "API key name must be 1..=128 characters".into(),
            ));
        }
        let generated = generate_scoped_api_key()
            .map_err(|e| TelegramError::Database(format!("API key generation failed: {e}")))?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let key_id = format!("key_{}", Uuid::new_v4().simple());
        let scope_strs: Vec<&str> = input.scopes.iter().map(|s| s.as_str()).collect();
        let scopes_json = serde_json::to_string(&scope_strs).unwrap_or_else(|_| "[]".into());

        self.pool.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO billing_api_keys (
                    key_id, workspace_id, owner_user_id, account_kind, name, key_prefix, key_hash,
                    permission_level, scopes_json, expires_at_ms, revoked_at_ms, last_used_at_ms,
                    created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL, ?11)",
                params![
                    key_id,
                    input.workspace_id,
                    input.owner_user_id.0 as i64,
                    account_kind_to_str(input.account_kind),
                    name,
                    generated.key_prefix,
                    generated.key_hash,
                    perm_level_to_str(input.permission_level),
                    scopes_json,
                    input.expires_at_ms,
                    now_ms,
                ],
            )
            .map_db()?;

            Ok(ScopedApiKey {
                key_id,
                workspace_id: input.workspace_id.clone(),
                owner_user_id: input.owner_user_id.0,
                account_kind: input.account_kind,
                name: name.to_string(),
                key_prefix: generated.key_prefix,
                permission_level: input.permission_level,
                scopes: input.scopes.clone(),
                expires_at_ms: input.expires_at_ms,
                revoked_at_ms: None,
                last_used_at_ms: None,
                created_at_ms: now_ms,
                secret_once: Some(generated.full_key),
            })
        })
    }

    /// Resolves a raw `fb_sk_*` secret via SHA-256 hash lookup + constant-time verification.
    pub fn billing_lookup_api_key_by_raw(&self, raw_key: &str) -> Result<Option<ScopedApiKey>> {
        let lookup_hash = hash_api_key(raw_key);
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {API_KEY_SELECT_COLS}, key_hash FROM billing_api_keys WHERE key_hash = ?1"
            );
            let found = conn
                .query_row(&sql, params![lookup_hash], |row| {
                    let key = api_key_from_row(row)?;
                    let stored_hash: String = row.get(12)?;
                    Ok((key, stored_hash))
                })
                .optional()
                .map_db()?;

            match found {
                Some((key, stored_hash)) if verify_api_key_hash(raw_key, &stored_hash) => {
                    Ok(Some(key))
                }
                _ => Ok(None),
            }
        })
    }

    pub fn billing_touch_api_key_last_used(&self, key_id: &str, now_ms: i64) -> Result<()> {
        if !should_flush_api_key_touch(key_id, now_ms) {
            return Ok(());
        }
        self.pool.with_transaction(|tx| {
            tx.execute(
                "UPDATE billing_api_keys SET last_used_at_ms = ?1 WHERE key_id = ?2",
                params![now_ms, key_id],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn billing_revoke_api_key(
        &self,
        workspace_id: &str,
        key_id: &str,
        now_ms: i64,
    ) -> Result<bool> {
        self.pool.with_transaction(|tx| {
            let changed = tx
                .execute(
                    "UPDATE billing_api_keys SET revoked_at_ms = COALESCE(revoked_at_ms, ?1)
                     WHERE workspace_id = ?2 AND key_id = ?3",
                    params![now_ms, workspace_id, key_id],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    /// Revokes an API key within `workspace_id`, optionally enforcing `owner_user_id = caller_user_id`
    /// when invoked by a non-admin `SelfKeys`-scoped caller.
    pub fn billing_revoke_api_key_for_caller(
        &self,
        workspace_id: &str,
        key_id: &str,
        caller_user_id: UserId,
        require_owner: bool,
        now_ms: i64,
    ) -> Result<bool> {
        if !require_owner {
            return self.billing_revoke_api_key(workspace_id, key_id, now_ms);
        }
        self.pool.with_transaction(|tx| {
            let changed = tx
                .execute(
                    "UPDATE billing_api_keys SET revoked_at_ms = COALESCE(revoked_at_ms, ?1)
                     WHERE workspace_id = ?2 AND key_id = ?3 AND owner_user_id = ?4",
                    params![now_ms, workspace_id, key_id, caller_user_id.0 as i64],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn billing_list_byok_providers(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<WorkspaceByokProvider>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT workspace_id, slug, provider_kind, base_url, api_key_secret,
                            send_identity, custom_cost_json, enabled, created_at_ms, updated_at_ms
                     FROM billing_workspace_byok_providers
                     WHERE workspace_id = ?1 ORDER BY slug ASC",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![workspace_id], raw_byok_from_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows.into_iter().map(|r| r.to_public_dto()).collect())
        })
    }

    pub fn billing_get_byok_provider_with_secret(
        &self,
        workspace_id: &str,
        slug: &str,
    ) -> Result<Option<BillingByokProviderRecord>> {
        self.pool.with_reader(|conn| {
            let raw = conn
                .query_row(
                    "SELECT workspace_id, slug, provider_kind, base_url, api_key_secret,
                            send_identity, custom_cost_json, enabled, created_at_ms, updated_at_ms
                     FROM billing_workspace_byok_providers
                     WHERE workspace_id = ?1 AND slug = ?2",
                    params![workspace_id, slug],
                    raw_byok_from_row,
                )
                .optional()
                .map_db()?;
            match raw {
                Some(row) => {
                    let key = derive_byok_master_key(conn)?;
                    Ok(Some(row.decrypt_into_record(&key)?))
                }
                None => Ok(None),
            }
        })
    }

    pub fn billing_upsert_byok_provider(
        &self,
        input: &UpsertByokProviderInput,
    ) -> Result<WorkspaceByokProvider> {
        let slug = input.slug.trim().to_ascii_lowercase();
        if slug.is_empty()
            || slug.len() > 64
            || !slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(TelegramError::Validation(
                "BYOK slug must be 1..=64 chars of [a-z0-9_-]".into(),
            ));
        }
        let base_url = input.base_url.trim();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(TelegramError::Validation(
                "BYOK base_url must start with http:// or https://".into(),
            ));
        }
        let now_ms = chrono::Utc::now().timestamp_millis();

        let custom_cfg = BillingByokCustomConfig {
            display_name: input.display_name.clone(),
            models: input.models.clone(),
            input_per_million_micros: input
                .custom_cost
                .as_ref()
                .map(|c| c.input_per_million_micros),
            output_per_million_micros: input
                .custom_cost
                .as_ref()
                .map(|c| c.output_per_million_micros),
            reasoning_per_million_micros: input
                .custom_cost
                .as_ref()
                .and_then(|c| c.reasoning_per_million_micros),
            cache_read_per_million_micros: input
                .custom_cost
                .as_ref()
                .map(|c| c.cache_read_per_million_micros),
            cache_write_5m_per_million_micros: input
                .custom_cost
                .as_ref()
                .map(|c| c.cache_write_5m_per_million_micros),
            cache_write_1h_per_million_micros: input
                .custom_cost
                .as_ref()
                .map(|c| c.cache_write_1h_per_million_micros),
        };
        let custom_json = serde_json::to_string(&custom_cfg).unwrap_or_else(|_| "{}".into());

        self.pool.with_transaction(|tx| {
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT api_key_secret, created_at_ms FROM billing_workspace_byok_providers
                     WHERE workspace_id = ?1 AND slug = ?2",
                    params![input.workspace_id, slug],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_db()?;

            let stored_secret = match input
                .api_key_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(plain) => {
                    let key = derive_byok_master_key(tx)?;
                    encrypt_byok_secret(&key, &input.workspace_id, &slug, plain)?
                }
                None => match &existing {
                    Some((prev, _)) => {
                        if prev.starts_with(BYOK_ENC_PREFIX) {
                            prev.clone()
                        } else {
                            let key = derive_byok_master_key(tx)?;
                            encrypt_byok_secret(&key, &input.workspace_id, &slug, prev)?
                        }
                    }
                    None => {
                        return Err(TelegramError::Validation(
                            "api_key_secret is required when creating a BYOK provider".into(),
                        ));
                    }
                },
            };
            let created_at_ms = existing.map(|(_, c)| c).unwrap_or(now_ms);

            tx.execute(
                "INSERT INTO billing_workspace_byok_providers (
                    workspace_id, slug, provider_kind, base_url, api_key_secret, send_identity,
                    custom_cost_json, enabled, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(workspace_id, slug) DO UPDATE SET
                     provider_kind = excluded.provider_kind,
                     base_url = excluded.base_url,
                     api_key_secret = excluded.api_key_secret,
                     send_identity = excluded.send_identity,
                     custom_cost_json = excluded.custom_cost_json,
                     enabled = excluded.enabled,
                     updated_at_ms = excluded.updated_at_ms",
                params![
                    input.workspace_id,
                    slug,
                    input.provider_kind.trim(),
                    base_url,
                    stored_secret,
                    if input.send_identity { 1i64 } else { 0i64 },
                    custom_json,
                    if input.enabled { 1i64 } else { 0i64 },
                    created_at_ms,
                    now_ms,
                ],
            )
            .map_db()?;

            let display_name = input
                .display_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("console-{slug}"));
            Ok(WorkspaceByokProvider {
                slug,
                workspace_id: input.workspace_id.clone(),
                provider_kind: input.provider_kind.trim().to_string(),
                display_name,
                base_url: Some(base_url.to_string()),
                send_identity: input.send_identity,
                enabled: input.enabled,
                models: input.models.clone(),
                created_at_ms,
                updated_at_ms: now_ms,
            })
        })
    }

    pub fn billing_delete_byok_provider(&self, workspace_id: &str, slug: &str) -> Result<bool> {
        self.pool.with_transaction(|tx| {
            let changed = tx.execute(
                    "DELETE FROM billing_workspace_byok_providers WHERE workspace_id = ?1 AND slug = ?2",
                    params![workspace_id, slug.trim().to_ascii_lowercase()],
                ).map_db()?;
            Ok(changed > 0)
        })
    }
}

fn compute_go_windows_snapshot_tx(
    conn: &Connection,
    workspace_id: &str,
    user_id: UserId,
    active_sub: Option<&BillingSubscriptionInfo>,
    plan_tier: BillingPlanId,
    now_ms: i64,
) -> Result<Option<GoAllowanceWindows>> {
    let effective_plan = active_sub.map(|s| s.plan_id).unwrap_or(plan_tier);
    if !effective_plan.is_go_plan() {
        return Ok(None);
    }
    let (sub_start, sub_end) = active_sub
        .map(|s| (s.current_period_start_ms, s.current_period_end_ms))
        .unwrap_or((0, 0));

    let rolling = load_or_init_go_window_tx(
        conn,
        workspace_id,
        user_id,
        "rolling",
        rolling_window_bounds(now_ms),
        now_ms,
        false,
    )?;
    let weekly = load_or_init_go_window_tx(
        conn,
        workspace_id,
        user_id,
        "weekly",
        weekly_window_bounds_utc(now_ms),
        now_ms,
        false,
    )?;
    let monthly = load_or_init_go_window_tx(
        conn,
        workspace_id,
        user_id,
        "monthly",
        monthly_window_bounds(sub_start, sub_end, now_ms),
        now_ms,
        false,
    )?;

    let eval = evaluate_go_windows(
        rolling.used_ppm.saturating_add(rolling.reserved_ppm),
        rolling.window_end_ms,
        weekly.used_ppm.saturating_add(weekly.reserved_ppm),
        weekly.window_end_ms,
        monthly.used_ppm.saturating_add(monthly.reserved_ppm),
        monthly.window_end_ms,
        0,
        now_ms,
    );
    Ok(Some(eval.windows))
}

fn has_stale_reservations_conn(conn: &Connection, workspace_id: &str, now_ms: i64) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM billing_usage_reservations
            WHERE workspace_id = ?1 AND state = 'reserved' AND expires_at_ms <= ?2
         )",
        params![workspace_id, now_ms],
        |r| r.get(0),
    )
    .map_db()
}

fn build_usage_limits_from_conn(
    conn: &Connection,
    ws: &BillingWorkspaceRecord,
    user_id: UserId,
    is_service_account: bool,
    public_base_url: &str,
    now_ms: i64,
) -> Result<UsageLimitsInfo> {
    let active_sub = get_active_subscription_tx(conn, &ws.workspace_id, now_ms)?;
    let go = compute_go_windows_snapshot_tx(
        conn,
        &ws.workspace_id,
        user_id,
        active_sub.as_ref(),
        ws.plan_tier,
        now_ms,
    )?;

    let member = get_member_tx(conn, &ws.workspace_id, user_id)?;
    let is_sa = is_service_account
        || member
            .as_ref()
            .is_some_and(|m| m.role.eq_ignore_ascii_case("service_account"));
    let member_tags = member.map(|m| m.tags).unwrap_or_default();

    let actor = BudgetActorContext {
        workspace_id: ws.workspace_id.clone(),
        user_id: user_id.0,
        is_service_account: is_sa,
        member_tags,
        model_id: String::new(),
        vendor: String::new(),
        input_price_per_million_micros: i64::MAX,
    };
    let named_policies = load_budget_policies_tx(conn, &ws.workspace_id, true)?;
    let mut summaries = Vec::new();
    for (name, policy) in named_policies {
        let mut probe_actor = actor.clone();
        if let Some(first_model) = policy.models.first() {
            probe_actor.model_id = first_model.clone();
        }
        if let Some(first_vendor) = policy.vendors.first() {
            probe_actor.vendor = first_vendor.clone();
        }
        let eval = evaluate_workspace_budgets_tx(conn, &probe_actor, now_ms, 0)?;
        if let Some(mut found) = eval
            .summaries
            .into_iter()
            .find(|s| s.policy_id == policy.policy_id)
        {
            found.name = name;
            summaries.push(found);
        }
    }

    let base = public_base_url.trim_end_matches('/');
    Ok(UsageLimitsInfo {
        workspace: UsageWorkspaceInfo {
            id: ws.workspace_id.clone(),
            name: Some(ws.name.clone()),
            usage_url: format!("{base}/billing/usage?workspace_id={}", ws.workspace_id),
        },
        go,
        budgets: summaries,
        credit_balance_micros: ws.credit_balance_micros,
        extra_usage_enabled: ws.extra_usage_enabled,
    })
}

fn build_summary_from_conn(
    conn: &Connection,
    ws: BillingWorkspaceRecord,
    user_id: UserId,
    invoices: Vec<BillingInvoice>,
    now_ms: i64,
) -> Result<BillingSummary> {
    let subscription = get_active_subscription_tx(conn, &ws.workspace_id, now_ms)?;
    let go_usage = compute_go_windows_snapshot_tx(
        conn,
        &ws.workspace_id,
        user_id,
        subscription.as_ref(),
        ws.plan_tier,
        now_ms,
    )?;
    let effective_plan = subscription
        .as_ref()
        .map(|s| s.plan_id)
        .unwrap_or(ws.plan_tier);
    let (day_start, day_end) = utc_day_bounds_ms(now_ms);
    let free_events: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM billing_usage_events
             WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
               AND created_at_ms >= ?3 AND created_at_ms < ?4",
            params![ws.workspace_id, user_id.0 as i64, day_start, day_end],
            |r| r.get(0),
        )
        .map_db()?;
    let free_reserved: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM billing_usage_reservations
             WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
               AND state = 'reserved' AND expires_at_ms > ?3",
            params![ws.workspace_id, user_id.0 as i64, now_ms],
            |r| r.get(0),
        )
        .map_db()?;
    let free_daily_requests_used =
        u32::try_from(free_events.saturating_add(free_reserved).max(0)).unwrap_or(u32::MAX);
    let free_daily_requests_limit =
        u32::try_from(free_daily_request_limit().max(0)).unwrap_or(u32::MAX);

    Ok(BillingSummary {
        workspace_id: ws.workspace_id,
        workspace_name: Some(ws.name),
        plan_tier: effective_plan,
        currency: ws.currency,
        credit_balance_micros: ws.credit_balance_micros,
        credit_limit_micros: ws.credit_limit_micros,
        invoiced_billing: ws.invoiced_billing,
        extra_usage_enabled: ws.extra_usage_enabled,
        pay_sub_with_credit: ws.pay_sub_with_credit,
        auto_recharge: ws.auto_recharge,
        subscription,
        go_usage,
        invoices,
        catalog: plan_catalog(),
        available_rails: Vec::new(),
        cny_per_usd_fen: fabushi_subscription::fx::cny_per_usd_fen_from_env(),
        hosted_gateway_ready: false,
        hosted_models_count: 0,
        free_daily_requests_used,
        free_daily_requests_limit,
    })
}

impl ServerDatabase {
    /// Returns OpenCode-compatible usage limits (`workspace`, optional 3-window `go`, monthly `budgets`).
    /// Uses the lock-free WAL reader pool on the common path when the workspace already exists
    /// and no stale reservations require expiration.
    pub fn billing_get_usage_limits(
        &self,
        workspace_id: &str,
        user_id: UserId,
        is_service_account: bool,
        public_base_url: &str,
        now_ms: i64,
    ) -> Result<UsageLimitsInfo> {
        let fast = self.pool.with_reader(|conn| {
            let Some(ws) = get_workspace_tx(conn, workspace_id)? else {
                return Ok(None);
            };
            if has_stale_reservations_conn(conn, &ws.workspace_id, now_ms)? {
                return Ok(None);
            }
            build_usage_limits_from_conn(
                conn,
                &ws,
                user_id,
                is_service_account,
                public_base_url,
                now_ms,
            )
            .map(Some)
        })?;
        if let Some(info) = fast {
            return Ok(info);
        }

        self.pool.with_transaction(|tx| {
            let ws = match get_workspace_tx(tx, workspace_id)? {
                Some(w) => w,
                None => ensure_personal_workspace_tx(tx, user_id, "", now_ms)?,
            };
            expire_stale_reservations_tx(tx, &ws.workspace_id, now_ms)?;
            build_usage_limits_from_conn(
                tx,
                &ws,
                user_id,
                is_service_account,
                public_base_url,
                now_ms,
            )
        })
    }

    /// Exports metered usage events from `billing_usage_events` over the trailing `days` window.
    pub fn billing_export_usage_events(
        &self,
        workspace_id: &str,
        days: u32,
        now_ms: i64,
    ) -> Result<Vec<BillingUsageExportRow>> {
        let clamped_days = i64::from(days.clamp(1, 365));
        let since_ms = now_ms.saturating_sub(clamped_days.saturating_mul(DAY_MS));
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT event_id, created_at_ms, workspace_id, user_id, api_key_id, session_id,
                            provider_id, model_id, billing_source, input_tokens, output_tokens,
                            reasoning_tokens, cache_read_tokens, cache_write_5m_tokens,
                            cache_write_1h_tokens, list_cost_micros, charged_micros, allowance_ppm,
                            ttft_ms, duration_ms
                     FROM billing_usage_events
                     WHERE workspace_id = ?1 AND created_at_ms >= ?2
                     ORDER BY created_at_ms DESC",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![workspace_id, since_ms], |r| {
                    let created_ms: i64 = r.get(1)?;
                    Ok(BillingUsageExportRow {
                        event_id: r.get(0)?,
                        timestamp_rfc3339: format_rfc3339_utc(created_ms),
                        workspace_id: r.get(2)?,
                        user_id: r.get::<_, i64>(3)? as u64,
                        api_key_id: r.get(4)?,
                        session_id: r.get(5)?,
                        provider_id: r.get(6)?,
                        model_id: r.get(7)?,
                        billing_source: r.get(8)?,
                        input_tokens: r.get::<_, i64>(9)?.max(0) as u64,
                        output_tokens: r.get::<_, i64>(10)?.max(0) as u64,
                        reasoning_tokens: r.get::<_, i64>(11)?.max(0) as u64,
                        cache_read_tokens: r.get::<_, i64>(12)?.max(0) as u64,
                        cache_write_5m_tokens: r.get::<_, i64>(13)?.max(0) as u64,
                        cache_write_1h_tokens: r.get::<_, i64>(14)?.max(0) as u64,
                        list_cost_micros: r.get(15)?,
                        charged_micros: r.get(16)?,
                        allowance_ppm: r.get(17)?,
                        ttft_ms: r.get(18)?,
                        duration_ms: r.get(19)?,
                    })
                })
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }

    /// Builds the full workspace `BillingSummary` (plan, balance, auto-recharge, Go meters, invoices, catalog).
    /// Uses the lock-free WAL reader pool on the common path without acquiring the writer lock.
    pub fn billing_get_summary(
        &self,
        workspace_id: &str,
        user_id: UserId,
        now_ms: i64,
    ) -> Result<BillingSummary> {
        let invoices = self.billing_list_invoices(workspace_id, 50)?;
        let fast = self.pool.with_reader(|conn| {
            let Some(ws) = get_workspace_tx(conn, workspace_id)? else {
                return Ok(None);
            };
            if has_stale_reservations_conn(conn, &ws.workspace_id, now_ms)? {
                return Ok(None);
            }
            build_summary_from_conn(conn, ws, user_id, invoices.clone(), now_ms).map(Some)
        })?;
        if let Some(summary) = fast {
            return Ok(summary);
        }

        self.pool.with_transaction(|tx| {
            let ws = match get_workspace_tx(tx, workspace_id)? {
                Some(w) => w,
                None => ensure_personal_workspace_tx(tx, user_id, "", now_ms)?,
            };
            expire_stale_reservations_tx(tx, &ws.workspace_id, now_ms)?;
            build_summary_from_conn(tx, ws, user_id, invoices, now_ms)
        })
    }

    /// Idempotently ensures v2.14.0 billing columns & indexes exist on upgraded databases that
    /// already applied V51 prior to v2.14.0.
    pub fn billing_ensure_schema_extensions(&self) -> Result<()> {
        self.pool.with_writer(|conn| {
            ensure_column_exists(conn, "billing_invoices", "credited_usd_micros", "INTEGER")?;
            ensure_column_exists(conn, "billing_invoices", "duration_days", "INTEGER")?;
            ensure_column_exists(
                conn,
                "billing_usage_events",
                "upstream_cost_micros",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            ensure_column_exists(
                conn,
                "billing_usage_events",
                "caller_kind",
                "TEXT NOT NULL DEFAULT 'gateway'",
            )?;
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_billing_subs_due ON billing_subscriptions(status, current_period_end_ms, next_retry_at_ms);
                 CREATE INDEX IF NOT EXISTS idx_billing_res_expires ON billing_usage_reservations(state, expires_at_ms);",
            )
            .map_db()?;
            Ok(())
        })
    }

    /// Returns all active member user IDs (always including the workspace owner) for WS fan-out.
    pub fn billing_workspace_member_user_ids(&self, workspace_id: &str) -> Result<Vec<UserId>> {
        self.pool.with_reader(|conn| {
            let mut ids: Vec<UserId> = Vec::new();
            let mut seen: HashSet<u64> = HashSet::new();
            if let Some(owner_uid) = conn
                .query_row(
                    "SELECT owner_user_id FROM billing_workspaces WHERE workspace_id = ?1",
                    params![workspace_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_db()?
            {
                let uid = owner_uid as u64;
                if seen.insert(uid) {
                    ids.push(UserId(uid));
                }
            }
            let mut stmt = conn
                .prepare_cached(
                    "SELECT user_id FROM billing_workspace_members
                     WHERE workspace_id = ?1 AND status = 'active'",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![workspace_id], |r| r.get::<_, i64>(0))
                .map_db()?;
            for row in rows {
                let uid = row.map_db()? as u64;
                if seen.insert(uid) {
                    ids.push(UserId(uid));
                }
            }
            Ok(ids)
        })
    }

    /// Returns `(used_today, daily_limit)` for curated Free model requests in the current UTC day.
    pub fn billing_get_free_daily_usage(
        &self,
        workspace_id: &str,
        user_id: UserId,
        now_ms: i64,
    ) -> Result<(u32, u32)> {
        let (day_start, day_end) = utc_day_bounds_ms(now_ms);
        let limit = u32::try_from(free_daily_request_limit().max(0)).unwrap_or(u32::MAX);
        let used = self.pool.with_reader(|conn| {
            let events: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_events
                     WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
                       AND created_at_ms >= ?3 AND created_at_ms < ?4",
                    params![workspace_id, user_id.0 as i64, day_start, day_end],
                    |r| r.get(0),
                )
                .map_db()?;
            let reserved: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_reservations
                     WHERE workspace_id = ?1 AND user_id = ?2 AND billing_source = 'free'
                       AND state = 'reserved' AND expires_at_ms > ?3",
                    params![workspace_id, user_id.0 as i64, now_ms],
                    |r| r.get(0),
                )
                .map_db()?;
            Ok(events.saturating_add(reserved).max(0))
        })?;
        Ok((u32::try_from(used).unwrap_or(u32::MAX), limit))
    }

    /// Lists recent immutable credit ledger entries for a workspace (newest first).
    pub fn billing_list_credit_ledger(
        &self,
        workspace_id: &str,
        limit: usize,
    ) -> Result<Vec<BillingCreditLedgerEntry>> {
        let cap = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT entry_id, workspace_id, user_id, kind, amount_micros, fee_micros,
                            balance_after_micros, idempotency_key, reference_id, description,
                            created_at_ms
                     FROM billing_credit_ledger
                     WHERE workspace_id = ?1
                     ORDER BY created_at_ms DESC
                     LIMIT ?2",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![workspace_id, cap], |r| {
                    Ok(BillingCreditLedgerEntry {
                        entry_id: r.get(0)?,
                        workspace_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        kind: r.get(3)?,
                        amount_micros: r.get(4)?,
                        fee_micros: r.get(5)?,
                        balance_after_micros: r.get(6)?,
                        idempotency_key: r.get(7)?,
                        reference_id: r.get(8)?,
                        description: r.get(9)?,
                        created_at_ms: r.get(10)?,
                    })
                })
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }

    /// Batch-generates cryptographically random redeem codes for Go duration passes or USD credit grants.
    pub fn billing_admin_batch_create_redeem_codes(
        &self,
        count: usize,
        plan_type: &str,
        days: u32,
        prefix: &str,
    ) -> Result<Vec<String>> {
        if count == 0 || count > 500 {
            return Err(TelegramError::Validation(
                "count must be between 1 and 500".into(),
            ));
        }
        let clean_plan = plan_type.trim().to_ascii_lowercase();
        let is_credit_grant = parse_redeem_credit_micros(&clean_plan).is_some();
        let is_valid_sub = matches!(clean_plan.as_str(), "go" | "go_plus" | "go_team");
        if !is_credit_grant && !is_valid_sub {
            return Err(TelegramError::Validation(
                "plan_type must be `go`, `go_plus`, `go_team`, `credits_usd:<N>`, or `credits:<micros>`"
                    .into(),
            ));
        }
        if is_valid_sub && (days == 0 || days > 3650) {
            return Err(TelegramError::Validation(
                "days must be between 1 and 3650 for subscription codes".into(),
            ));
        }
        let effective_days = if is_credit_grant { 1 } else { days };

        let clean_prefix: String = prefix
            .trim()
            .to_ascii_uppercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(16)
            .collect();
        let effective_prefix = if clean_prefix.is_empty() {
            "FABUSHI".to_string()
        } else {
            clean_prefix
        };

        const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let mut created = Vec::with_capacity(count);
            for _ in 0..count {
                let mut rand_bytes = [0u8; 12];
                getrandom::getrandom(&mut rand_bytes).map_err(|e| {
                    TelegramError::Internal(format!("Redeem code RNG failed: {e}"))
                })?;
                let mut seg = [0u8; 12];
                for (i, b) in rand_bytes.iter().enumerate() {
                    seg[i] = ALPHABET[(*b as usize) % ALPHABET.len()];
                }
                let code = format!(
                    "{}-{}-{}-{}",
                    effective_prefix,
                    std::str::from_utf8(&seg[0..4]).unwrap_or("AAAA"),
                    std::str::from_utf8(&seg[4..8]).unwrap_or("BBBB"),
                    std::str::from_utf8(&seg[8..12]).unwrap_or("CCCC"),
                );
                tx.execute(
                    "INSERT INTO redeem_codes (code, days, plan_type, used, created_at_ms)
                     VALUES (?1, ?2, ?3, 0, ?4)",
                    params![code, i64::from(effective_days), clean_plan, now_ms],
                )
                .map_db()?;
                created.push(code);
            }
            Ok(created)
        })
    }

    /// Aggregates platform-wide billing KPIs, 30d revenue vs upstream cost, and gross margin.
    pub fn billing_admin_overview_stats(
        &self,
        now_ms: i64,
        cny_per_usd_fen: i64,
    ) -> Result<AdminBillingOverviewDbStats> {
        let since_30d_ms = now_ms.saturating_sub(30 * DAY_MS);
        let safe_fx_fen = cny_per_usd_fen.clamp(100, 5_000);
        self.pool.with_reader(|conn| {
            let mut workspaces_by_plan: HashMap<String, i64> = HashMap::new();
            let mut total_workspaces: i64 = 0;
            {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT plan_tier, COUNT(*) FROM billing_workspaces GROUP BY plan_tier",
                    )
                    .map_db()?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                    .map_db()?;
                for row in rows {
                    let (plan, cnt) = row.map_db()?;
                    total_workspaces = total_workspaces.saturating_add(cnt);
                    workspaces_by_plan.insert(plan, cnt);
                }
            }

            let active_subscriptions: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_subscriptions
                     WHERE status = 'active' AND current_period_end_ms > ?1",
                    params![now_ms],
                    |r| r.get(0),
                )
                .map_db()?;
            let grace_retry_subscriptions: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_subscriptions WHERE status = 'grace_retry'",
                    [],
                    |r| r.get(0),
                )
                .map_db()?;
            let total_credit_balance_micros: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(credit_balance_micros), 0) FROM billing_workspaces",
                    [],
                    |r| r.get(0),
                )
                .map_db()?;
            let open_reservations: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_reservations
                     WHERE state = 'reserved' AND expires_at_ms > ?1",
                    params![now_ms],
                    |r| r.get(0),
                )
                .map_db()?;

            let (billed_usage_30d_micros, list_usage_30d_micros, upstream_cost_30d_micros): (
                i64,
                i64,
                i64,
            ) = conn
                .query_row(
                    "SELECT COALESCE(SUM(charged_micros), 0),
                            COALESCE(SUM(list_cost_micros), 0),
                            COALESCE(SUM(upstream_cost_micros), 0)
                     FROM billing_usage_events
                     WHERE created_at_ms >= ?1",
                    params![since_30d_ms],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_db()?;

            let mut usage_events_30d_by_caller_kind: HashMap<String, i64> = HashMap::new();
            {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT caller_kind, COUNT(*) FROM billing_usage_events
                         WHERE created_at_ms >= ?1 GROUP BY caller_kind",
                    )
                    .map_db()?;
                let rows = stmt
                    .query_map(params![since_30d_ms], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .map_db()?;
                for row in rows {
                    let (kind, cnt) = row.map_db()?;
                    usage_events_30d_by_caller_kind.insert(kind, cnt);
                }
            }

            let mut paid_subscription_invoices_30d_usd_micros: i64 = 0;
            let mut paid_topup_invoices_30d_usd_micros: i64 = 0;
            {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT entry_kind, currency, subtotal_micros, credited_usd_micros
                         FROM billing_invoices
                         WHERE status = 'paid' AND COALESCE(paid_at_ms, created_at_ms) >= ?1",
                    )
                    .map_db()?;
                let rows = stmt
                    .query_map(params![since_30d_ms], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                        ))
                    })
                    .map_db()?;
                for row in rows {
                    let (entry_kind, currency, subtotal, credited_usd) = row.map_db()?;
                    let usd_micros = if let Some(c) = credited_usd.filter(|&v| v > 0) {
                        c
                    } else if currency.eq_ignore_ascii_case("USD") {
                        subtotal.max(0)
                    } else if currency.eq_ignore_ascii_case("CNY") {
                        ((i128::from(subtotal.max(0)) * 100) / i128::from(safe_fx_fen)) as i64
                    } else {
                        subtotal.max(0)
                    };
                    if entry_kind.starts_with("subscription:") {
                        paid_subscription_invoices_30d_usd_micros =
                            paid_subscription_invoices_30d_usd_micros.saturating_add(usd_micros);
                    } else {
                        paid_topup_invoices_30d_usd_micros =
                            paid_topup_invoices_30d_usd_micros.saturating_add(usd_micros);
                    }
                }
            }

            let recognized_revenue_30d_micros = paid_subscription_invoices_30d_usd_micros
                .saturating_add(billed_usage_30d_micros);
            let gross_margin_30d_micros =
                recognized_revenue_30d_micros.saturating_sub(upstream_cost_30d_micros);

            Ok(AdminBillingOverviewDbStats {
                total_workspaces,
                workspaces_by_plan,
                active_subscriptions,
                grace_retry_subscriptions,
                total_credit_balance_micros,
                open_reservations,
                billed_usage_30d_micros,
                list_usage_30d_micros,
                paid_subscription_invoices_30d_usd_micros,
                paid_topup_invoices_30d_usd_micros,
                recognized_revenue_30d_micros,
                upstream_cost_30d_micros,
                gross_margin_30d_micros,
                usage_events_30d_by_caller_kind,
            })
        })
    }
}

/// Platform-wide billing analytics and margin metrics returned for Admin overview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminBillingOverviewDbStats {
    pub total_workspaces: i64,
    pub workspaces_by_plan: HashMap<String, i64>,
    pub active_subscriptions: i64,
    pub grace_retry_subscriptions: i64,
    pub total_credit_balance_micros: i64,
    pub open_reservations: i64,
    pub billed_usage_30d_micros: i64,
    pub list_usage_30d_micros: i64,
    pub paid_subscription_invoices_30d_usd_micros: i64,
    pub paid_topup_invoices_30d_usd_micros: i64,
    pub recognized_revenue_30d_micros: i64,
    pub upstream_cost_30d_micros: i64,
    pub gross_margin_30d_micros: i64,
    pub usage_events_30d_by_caller_kind: HashMap<String, i64>,
}

fn ensure_column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
    col_def: &str,
) -> Result<()> {
    let pragma_sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma_sql).map_db()?;
    let existing: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_db()?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_db()?;
    drop(stmt);
    if existing.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        return Ok(());
    }
    let alter_sql = format!("ALTER TABLE {table} ADD COLUMN {column} {col_def}");
    match conn.execute_batch(&alter_sql) {
        Ok(()) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column name") => Ok(()),
        Err(e) => Err(TelegramError::Database(format!(
            "Failed adding column {table}.{column}: {e}"
        ))),
    }
}

