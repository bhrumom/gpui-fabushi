use crate::auth::{MAX_PASSWORD_BYTES, hash_password, verify_password};
use crate::db::{
    DeviceSyncApproveOutcome, DeviceSyncDenyOutcome, DeviceSyncPollOutcome, ServerDatabase,
    UserVaultUpsertOutcome,
};
use crate::routes::{err_resp, map_client_err};
use crate::server::{AppState, AuthBearer};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STD};
use chrono::Utc;
use fabushi_core::types::UserId;
use fabushi_proto::miniapp_repo_contracts::USER_VAULT_CATEGORY_DEVELOPER_KEYS;
use fabushi_proto::user_vault::{
    AccountWrapKeyResponse, ApproveDeviceSyncRequest, Argon2KdfParamsDto,
    AuthCustodyUpdateResponse, ChangePasswordRequest, DEVICE_SYNC_CODE_DOMAIN_V1,
    DeviceSyncActionResponse, DeviceSyncRequestBody, KdfParamsResponse,
    PendingDeviceSyncListResponse, USER_VAULT_CATEGORY_AI_OAUTH,
    USER_VAULT_CATEGORY_BROWSER_BOOKMARKS, USER_VAULT_CATEGORY_BROWSER_COOKIE,
    USER_VAULT_CATEGORY_BROWSER_HISTORY, USER_VAULT_CATEGORY_BROWSER_SETTINGS,
    USER_VAULT_CATEGORY_BROWSER_TABS, USER_VAULT_CATEGORY_FINGERPRINT_PROFILE,
    USER_VAULT_CATEGORY_PASSWORD, USER_VAULT_CATEGORY_VAULT_CONTACT,
    USER_VAULT_CATEGORY_VAULT_ENV_SECRET, USER_VAULT_CATEGORY_VAULT_LOGIN,
    USER_VAULT_CATEGORY_VAULT_MANAGED_ACCOUNT, USER_VAULT_CATEGORY_VAULT_PAYMENT,
    USER_VAULT_ENVELOPE_SCHEMA_V2, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    USER_VAULT_KDF_ALG_ARGON2ID, USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2,
    USER_VAULT_KDF_ALG_DUAL_FACTOR_V2, USER_VAULT_KDF_ALG_SPLIT_KEY_V2, USER_VAULT_TIER_0,
    USER_VAULT_TIER_1, USER_VAULT_TIER_2, UpgradeSplitKeyRequest, UpsertUserVaultItemResponse,
    UpsertUserVaultItemV2Request, UserVaultEnvelopeV2Response, UserVaultKeyEnvelopeV2Dto,
    is_tier0_vault_v2_category,
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_VAULT_CIPHERTEXT_BYTES: usize = 24 * 1024 * 1024;
const MAX_VAULT_NONCE_BYTES: usize = 128;
const MAX_VAULT_ITEM_KEY_LEN: usize = 128;
const DEVICE_SYNC_TTL_SECS: i64 = 600;
const MAX_DEVICE_NAME_LEN: usize = 128;
const DUAL_FACTOR_OUTER_WRAPPED_LEN: usize = 88;
const ACCOUNT_SYNC_KEK_HKDF_SALT: &[u8] = b"fabushi-account-browser-sync-kek-v1";

fn validate_category(category: &str) -> Result<&'static str, Response> {
    match category.trim() {
        USER_VAULT_CATEGORY_PASSWORD => Ok(USER_VAULT_CATEGORY_PASSWORD),
        USER_VAULT_CATEGORY_BROWSER_COOKIE => Ok(USER_VAULT_CATEGORY_BROWSER_COOKIE),
        USER_VAULT_CATEGORY_AI_OAUTH => Ok(USER_VAULT_CATEGORY_AI_OAUTH),
        USER_VAULT_CATEGORY_DEVELOPER_KEYS => Ok(USER_VAULT_CATEGORY_DEVELOPER_KEYS),
        USER_VAULT_CATEGORY_BROWSER_HISTORY => Ok(USER_VAULT_CATEGORY_BROWSER_HISTORY),
        USER_VAULT_CATEGORY_BROWSER_BOOKMARKS => Ok(USER_VAULT_CATEGORY_BROWSER_BOOKMARKS),
        USER_VAULT_CATEGORY_BROWSER_TABS => Ok(USER_VAULT_CATEGORY_BROWSER_TABS),
        USER_VAULT_CATEGORY_BROWSER_SETTINGS => Ok(USER_VAULT_CATEGORY_BROWSER_SETTINGS),
        USER_VAULT_CATEGORY_FINGERPRINT_PROFILE => Ok(USER_VAULT_CATEGORY_FINGERPRINT_PROFILE),
        USER_VAULT_CATEGORY_VAULT_LOGIN => Ok(USER_VAULT_CATEGORY_VAULT_LOGIN),
        USER_VAULT_CATEGORY_VAULT_PAYMENT => Ok(USER_VAULT_CATEGORY_VAULT_PAYMENT),
        USER_VAULT_CATEGORY_VAULT_CONTACT => Ok(USER_VAULT_CATEGORY_VAULT_CONTACT),
        USER_VAULT_CATEGORY_VAULT_ENV_SECRET => Ok(USER_VAULT_CATEGORY_VAULT_ENV_SECRET),
        USER_VAULT_CATEGORY_VAULT_MANAGED_ACCOUNT => Ok(USER_VAULT_CATEGORY_VAULT_MANAGED_ACCOUNT),
        _ => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_category",
            "category must be a recognized user vault v1 or v2 category",
        )),
    }
}

fn normalize_and_validate_tier(raw: Option<&str>) -> Result<Option<&'static str>, Response> {
    let Some(t) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match t.to_ascii_lowercase().as_str() {
        "tier0" | "tier-0" | "tier_0" => Ok(Some(USER_VAULT_TIER_0)),
        "tier1" | "tier-1" | "tier_1" => Ok(Some(USER_VAULT_TIER_1)),
        "tier2" | "tier-2" | "tier_2" => Ok(Some(USER_VAULT_TIER_2)),
        _ => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_tier",
            "tier must be one of: tier0, tier1, tier2",
        )),
    }
}

fn validate_item_key(item_key: &str) -> Result<&str, Response> {
    let trimmed = item_key.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VAULT_ITEM_KEY_LEN {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_item_key",
            "item_key must be 1..=128 characters",
        ));
    }
    if trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_item_key",
            "item_key contains unsupported characters",
        ));
    }
    Ok(trimmed)
}

fn decode_b64_bounded(
    raw: &str,
    field: &str,
    min_bytes: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, Response> {
    let trimmed = raw.trim();
    if trimmed.is_empty() && min_bytes == 0 {
        return Ok(Vec::new());
    }
    let decoded = BASE64_STD.decode(trimmed).map_err(|_| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_base64",
            &format!("{field} must be valid standard base64"),
        )
    })?;
    if decoded.len() < min_bytes || decoded.len() > max_bytes {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_payload_size",
            &format!("{field} decoded byte length must be within {min_bytes}..={max_bytes}"),
        ));
    }
    Ok(decoded)
}

pub(crate) fn validate_kdf_params(params: Argon2KdfParamsDto) -> Result<(), Response> {
    if !(1024..=1_048_576).contains(&params.m_cost_kib)
        || !(1..=64).contains(&params.t_cost)
        || !(1..=16).contains(&params.p_cost)
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_kdf_params",
            "Argon2id KDF cost parameters are out of allowed bounds",
        ));
    }
    Ok(())
}

pub(crate) fn validate_split_key_salt_b64(raw: &str) -> Result<(), Response> {
    decode_b64_bounded(raw, "auth_salt_b64", 16, 16)?;
    Ok(())
}

pub(crate) fn validate_split_key_verifier_b64(raw: &str) -> Result<(), Response> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auth_verifier",
            "auth_verifier_b64 cannot be empty",
        ));
    }
    if trimmed.as_bytes().len() > MAX_PASSWORD_BYTES {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auth_verifier",
            "auth_verifier_b64 exceeds maximum allowed length",
        ));
    }
    decode_b64_bounded(trimmed, "auth_verifier_b64", 32, 128)?;
    Ok(())
}

fn validate_envelope_v2(
    env: &UserVaultKeyEnvelopeV2Dto,
) -> Result<Option<&'static str>, Response> {
    if env.key_version == 0 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_key_version",
            "key_version must be >= 1",
        ));
    }
    if env.schema_v == 0 || env.schema_v > 10 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_schema_v",
            "schema_v must be within 1..=10",
        ));
    }
    if env.recovery_generation == 0 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_recovery_generation",
            "recovery_generation must be >= 1",
        ));
    }
    let normalized_tier = normalize_and_validate_tier(env.tier.as_deref())?;
    let alg = env.kdf_alg.trim();
    if !matches!(
        alg,
        USER_VAULT_KDF_ALG_ARGON2ID
            | USER_VAULT_KDF_ALG_SPLIT_KEY_V2
            | USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2
            | USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1
            | USER_VAULT_KDF_ALG_DUAL_FACTOR_V2
    ) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_kdf_alg",
            "kdf_alg must be one of: dual_factor_v2, split_key_v2, device_keychain_v2, account_key_v1, argon2id",
        ));
    }

    // Stage 1 hard isolation gate: Tier-0 or `zk == true` envelope with `account_key_v1` -> 403 Forbidden.
    if alg == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1
        && (normalized_tier == Some(USER_VAULT_TIER_0) || env.zk == Some(true))
    {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "tier0_account_key_forbidden",
            "Tier-0 or zero-knowledge vault envelope cannot use non-zero-knowledge account_key_v1",
        ));
    }

    validate_kdf_params(Argon2KdfParamsDto {
        m_cost_kib: env.kdf_m_cost_kib,
        t_cost: env.kdf_t_cost,
        p_cost: env.kdf_p_cost,
    })?;

    if alg == USER_VAULT_KDF_ALG_DUAL_FACTOR_V2 {
        if env.zk == Some(false) {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_zk_flag",
                "dual_factor_v2 envelope must have zk=true",
            ));
        }
        let dkid = env
            .device_key_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        if dkid.is_empty() || dkid.len() > 128 {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_device_key_id",
                "dual_factor_v2 envelope requires device_key_id (1..=128 chars)",
            ));
        }
        decode_b64_bounded(&env.kdf_salt_b64, "kdf_salt_b64", 16, 64)?;
        decode_b64_bounded(
            &env.wrapped_root_key_b64,
            "wrapped_root_key_b64",
            DUAL_FACTOR_OUTER_WRAPPED_LEN,
            DUAL_FACTOR_OUTER_WRAPPED_LEN,
        )?;
        if !env.recovery_used {
            let rec = env
                .recovery_wrapped_root_key_b64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_recovery_wrapped_root_key",
                        "dual_factor_v2 with recovery_used=false requires recovery_wrapped_root_key_b64",
                    )
                })?;
            decode_b64_bounded(rec, "recovery_wrapped_root_key_b64", 16, 256)?;
        } else if let Some(ref rec) = env.recovery_wrapped_root_key_b64 {
            if !rec.trim().is_empty() {
                decode_b64_bounded(rec, "recovery_wrapped_root_key_b64", 16, 256)?;
            }
        }
    } else if alg == USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2 {
        if !env.kdf_salt_b64.trim().is_empty() {
            decode_b64_bounded(&env.kdf_salt_b64, "kdf_salt_b64", 8, 64)?;
        }
        if !env.wrapped_root_key_b64.trim().is_empty() {
            decode_b64_bounded(&env.wrapped_root_key_b64, "wrapped_root_key_b64", 16, 256)?;
        }
        if !env.recovery_used {
            let rec = env
                .recovery_wrapped_root_key_b64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    err_resp(
                        StatusCode::BAD_REQUEST,
                        "missing_recovery_wrapped_root_key",
                        "device_keychain_v2 requires recovery_wrapped_root_key_b64",
                    )
                })?;
            decode_b64_bounded(rec, "recovery_wrapped_root_key_b64", 16, 256)?;
        }
    } else if alg == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1 {
        if !env.kdf_salt_b64.trim().is_empty() {
            decode_b64_bounded(&env.kdf_salt_b64, "kdf_salt_b64", 8, 64)?;
        }
        decode_b64_bounded(&env.wrapped_root_key_b64, "wrapped_root_key_b64", 16, 256)?;
        if let Some(ref rec) = env.recovery_wrapped_root_key_b64 {
            if !rec.trim().is_empty() {
                decode_b64_bounded(rec, "recovery_wrapped_root_key_b64", 16, 256)?;
            }
        }
    } else {
        decode_b64_bounded(&env.kdf_salt_b64, "kdf_salt_b64", 8, 64)?;
        decode_b64_bounded(&env.wrapped_root_key_b64, "wrapped_root_key_b64", 16, 256)?;
        if let Some(ref rec) = env.recovery_wrapped_root_key_b64 {
            if !rec.trim().is_empty() {
                decode_b64_bounded(rec, "recovery_wrapped_root_key_b64", 16, 256)?;
            }
        }
    }
    Ok(normalized_tier)
}

pub(crate) fn put_user_vault_envelope_for_user(
    db: &ServerDatabase,
    user_id: UserId,
    req: &UserVaultKeyEnvelopeV2Dto,
    now_ms: i64,
) -> Result<UserVaultKeyEnvelopeV2Dto, Response> {
    let normalized_tier = validate_envelope_v2(req)?;
    let existing = db
        .get_user_vault_envelope_v2(user_id)
        .map_err(map_client_err)?;

    let alg = req.kdf_alg.trim();
    if let Some(ref prev) = existing {
        let prev_tier_norm = normalize_and_validate_tier(prev.tier.as_deref()).unwrap_or(None);
        let prev_is_protected_v2 = prev.kdf_alg.trim() == USER_VAULT_KDF_ALG_DUAL_FACTOR_V2
            || prev_tier_norm == Some(USER_VAULT_TIER_0)
            || (prev.schema_v >= USER_VAULT_ENVELOPE_SCHEMA_V2 && prev.zk == Some(true));
        if prev_is_protected_v2
            && (alg == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1
                || req.zk == Some(false)
                || req.schema_v < prev.schema_v)
        {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "envelope_v2_downgrade_forbidden",
                "Cannot downgrade Tier-0 or Envelope v2 zero-knowledge vault to account_key_v1 or lower schema_v",
            ));
        }

        if req.recovery_generation < prev.recovery_generation {
            return Err(err_resp(
                StatusCode::CONFLICT,
                "stale_recovery_generation",
                "recovery_generation cannot decrease",
            ));
        }
        if req.recovery_generation == prev.recovery_generation
            && prev.recovery_used
            && !req.recovery_used
        {
            return Err(err_resp(
                StatusCode::CONFLICT,
                "recovery_already_used",
                "Used recovery code generation cannot be reset without incrementing recovery_generation",
            ));
        }
    }

    let mut normalized = req.clone();
    if alg == USER_VAULT_KDF_ALG_DUAL_FACTOR_V2 {
        normalized.schema_v = normalized.schema_v.max(USER_VAULT_ENVELOPE_SCHEMA_V2);
        normalized.tier = Some(
            normalized_tier
                .unwrap_or(USER_VAULT_TIER_0)
                .to_string(),
        );
        normalized.zk = Some(true);
    } else {
        normalized.tier = normalized_tier.map(ToOwned::to_owned);
        if normalized.zk.is_none() {
            normalized.zk = Some(alg != USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1);
        }
    }
    if normalized.recovery_used {
        normalized.base.recovery_wrapped_root_key_b64 = None;
    }

    db.upsert_user_vault_envelope_v2(user_id, &normalized, now_ms)
        .map_err(map_client_err)
}

pub(crate) fn put_user_vault_item_for_user(
    db: &ServerDatabase,
    user_id: UserId,
    category: &str,
    item_key: &str,
    req: &UpsertUserVaultItemV2Request,
    now_ms: i64,
) -> Result<UpsertUserVaultItemResponse, Response> {
    let valid_category = validate_category(category)?;
    let valid_key = validate_item_key(item_key)?;
    if req.schema_v == 0 || req.schema_v > 10 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_schema_v",
            "schema_v must be within 1..=10",
        ));
    }
    let normalized_tier = normalize_and_validate_tier(req.tier.as_deref())?;

    if let Some(exp) = req.expected_revision {
        if exp < 0 {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_expected_revision",
                "expected_revision must be >= 0",
            ));
        }
    }
    if req.deleted {
        if !req.nonce_b64.trim().is_empty() {
            decode_b64_bounded(&req.nonce_b64, "nonce_b64", 1, MAX_VAULT_NONCE_BYTES)?;
        }
        if !req.ciphertext_b64.trim().is_empty() {
            decode_b64_bounded(
                &req.ciphertext_b64,
                "ciphertext_b64",
                1,
                MAX_VAULT_CIPHERTEXT_BYTES,
            )?;
        }
    } else {
        decode_b64_bounded(&req.nonce_b64, "nonce_b64", 1, MAX_VAULT_NONCE_BYTES)?;
        decode_b64_bounded(
            &req.ciphertext_b64,
            "ciphertext_b64",
            1,
            MAX_VAULT_CIPHERTEXT_BYTES,
        )?;
    }

    // Stage 1 hard server-side enforcement:
    // Any Tier-0 write (`tier == "tier0"`, v2 Tier-0 categories `vault_login`/`vault_payment`/`vault_env_secret`,
    // or Envelope v2 `password`/`ai_oauth` writes) under `account_key_v1` / non-ZK MUST fail with HTTP 403!
    let item_is_tier0 = normalized_tier == Some(USER_VAULT_TIER_0)
        || is_tier0_vault_v2_category(valid_category)
        || (req.schema_v >= USER_VAULT_ENVELOPE_SCHEMA_V2
            && matches!(
                valid_category,
                USER_VAULT_CATEGORY_PASSWORD | USER_VAULT_CATEGORY_AI_OAUTH
            )
            && normalized_tier.is_none());

    if item_is_tier0 {
        let req_is_non_zk = req
            .kdf_alg
            .as_deref()
            .map(str::trim)
            == Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1)
            || req.zk == Some(false);
        let env_is_non_zk = db
            .get_user_vault_envelope_v2(user_id)
            .map_err(map_client_err)?
            .is_some_and(|env| {
                env.kdf_alg.trim() == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1 || env.zk == Some(false)
            });
        if req_is_non_zk || env_is_non_zk {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "tier0_account_key_forbidden",
                "Tier-0 vault asset write rejected under non-zero-knowledge account_key_v1 custody",
            ));
        }
    }

    let mut normalized_req = req.clone();
    normalized_req.tier = normalized_tier
        .or_else(|| {
            if is_tier0_vault_v2_category(valid_category) {
                Some(USER_VAULT_TIER_0)
            } else {
                None
            }
        })
        .map(ToOwned::to_owned);

    match db
        .upsert_user_vault_item_v2(user_id, valid_category, valid_key, &normalized_req, now_ms)
        .map_err(map_client_err)?
    {
        UserVaultUpsertOutcome::Saved(resp) => Ok(resp),
        UserVaultUpsertOutcome::Conflict { expected, current } => Err(err_resp(
            StatusCode::CONFLICT,
            "revision_conflict",
            &format!("expected revision {expected} does not match current revision {current}"),
        )),
    }
}

fn compute_deterministic_fake_salt(secret: &[u8; 32], normalized_identifier: &str) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret)
        .expect("HMAC-SHA256 accepts arbitrary 32-byte key");
    mac.update(b"kdf-fake-salt:");
    mac.update(normalized_identifier.as_bytes());
    let digest = mac.finalize().into_bytes();
    BASE64_STD.encode(&digest[..16])
}

fn compute_device_sync_verification_code(pubkey_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DEVICE_SYNC_CODE_DOMAIN_V1);
    hasher.update(pubkey_bytes);
    let digest = hasher.finalize();
    let code = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", code / 1_000, code % 1_000)
}

fn validate_x25519_pubkey_b64(raw: &str, field: &str) -> Result<Vec<u8>, Response> {
    let bytes = decode_b64_bounded(raw, field, 32, 32)?;
    if bytes.iter().all(|&b| b == 0) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_public_key",
            &format!("{field} cannot be all zeros"),
        ));
    }
    Ok(bytes)
}

pub async fn auth_kdf_params(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let raw_ident = params
        .get("username")
        .or_else(|| params.get("username_or_email"))
        .map(String::as_str)
        .unwrap_or("");
    let normalized = raw_ident.trim().to_lowercase();
    if normalized.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_username",
            "username query parameter is required",
        );
    }

    match state.db.get_user_split_key_auth_by_identifier(&normalized) {
        Ok(Some(rec)) => {
            if rec.auth_version == 2 {
                (
                    StatusCode::OK,
                    Json(KdfParamsResponse {
                        auth_version: 2,
                        auth_salt_b64: rec.auth_salt_b64.unwrap_or_default(),
                        kdf_params: rec.kdf_params,
                    }),
                )
                    .into_response()
            } else {
                (
                    StatusCode::OK,
                    Json(KdfParamsResponse {
                        auth_version: 1,
                        auth_salt_b64: String::new(),
                        kdf_params: Argon2KdfParamsDto::default(),
                    }),
                )
                    .into_response()
            }
        }
        Ok(None) => {
            if state
                .session_manager
                .get_user_by_username(&normalized)
                .or_else(|| state.session_manager.get_user_by_email(&normalized))
                .is_some()
            {
                return (
                    StatusCode::OK,
                    Json(KdfParamsResponse {
                        auth_version: 1,
                        auth_salt_b64: String::new(),
                        kdf_params: Argon2KdfParamsDto::default(),
                    }),
                )
                    .into_response();
            }
            let fake_salt_b64 =
                compute_deterministic_fake_salt(&state.kdf_fake_salt_secret, &normalized);
            (
                StatusCode::OK,
                Json(KdfParamsResponse {
                    auth_version: 2,
                    auth_salt_b64: fake_salt_b64,
                    kdf_params: Argon2KdfParamsDto::default(),
                }),
            )
                .into_response()
        }
        Err(e) => map_client_err(e),
    }
}

pub async fn auth_upgrade_split_key(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpgradeSplitKeyRequest>,
) -> Response {
    if req.old_password.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_credentials",
            "old_password cannot be empty",
        );
    }
    if let Err(r) = validate_split_key_salt_b64(&req.auth_salt_b64) {
        return r;
    }
    if let Err(r) = validate_split_key_verifier_b64(&req.auth_verifier_b64) {
        return r;
    }
    if let Err(r) = validate_kdf_params(req.kdf_params) {
        return r;
    }

    let rec = match state.db.get_user_split_key_auth_by_id(auth.user_id) {
        Ok(Some(r)) => r,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "user_not_found", "User not found"),
        Err(e) => return map_client_err(e),
    };
    if rec.auth_version != 1 {
        return err_resp(
            StatusCode::CONFLICT,
            "already_upgraded",
            "Account is already using Split-Key v2",
        );
    }
    let Some(ref current_hash) = rec.password_hash else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "no_password_configured",
            "Passwordless account cannot upgrade legacy password",
        );
    };
    if !verify_password(&req.old_password, current_hash) {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Current password is incorrect",
        );
    }

    let new_hash = match hash_password(req.auth_verifier_b64.trim()) {
        Ok(h) => h,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_auth_verifier",
                &e.to_string(),
            );
        }
    };
    let now_ms = Utc::now().timestamp_millis();
    if let Err(e) = state.db.update_user_password_and_split_key(
        auth.user_id,
        &new_hash,
        2,
        req.auth_salt_b64.trim(),
        req.kdf_params,
        now_ms,
    ) {
        return map_client_err(e);
    }
    state
        .session_manager
        .update_password_hash(auth.user_id, new_hash);

    (
        StatusCode::OK,
        Json(AuthCustodyUpdateResponse {
            ok: true,
            auth_version: 2,
        }),
    )
        .into_response()
}

pub async fn auth_change_password(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChangePasswordRequest>,
) -> Response {
    if req.auth_version != 2 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_auth_version",
            "change-password requires auth_version == 2",
        );
    }
    if req.old_secret.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_credentials",
            "old_secret cannot be empty",
        );
    }
    if let Err(r) = validate_split_key_salt_b64(&req.new_auth_salt_b64) {
        return r;
    }
    if let Err(r) = validate_split_key_verifier_b64(&req.new_auth_verifier_b64) {
        return r;
    }
    if let Err(r) = validate_kdf_params(req.new_kdf_params) {
        return r;
    }

    let rec = match state.db.get_user_split_key_auth_by_id(auth.user_id) {
        Ok(Some(r)) => r,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "user_not_found", "User not found"),
        Err(e) => return map_client_err(e),
    };
    let Some(ref current_hash) = rec.password_hash else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "no_password_configured",
            "Account has no password configured",
        );
    };
    let candidate = if rec.auth_version == 2 {
        req.old_secret.trim()
    } else {
        req.old_secret.as_str()
    };
    if !verify_password(candidate, current_hash) {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Current credential is incorrect",
        );
    }

    let new_hash = match hash_password(req.new_auth_verifier_b64.trim()) {
        Ok(h) => h,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_auth_verifier",
                &e.to_string(),
            );
        }
    };
    let now_ms = Utc::now().timestamp_millis();
    if let Err(e) = state.db.update_user_password_and_split_key(
        auth.user_id,
        &new_hash,
        2,
        req.new_auth_salt_b64.trim(),
        req.new_kdf_params,
        now_ms,
    ) {
        return map_client_err(e);
    }
    state
        .session_manager
        .update_password_hash(auth.user_id, new_hash);

    (
        StatusCode::OK,
        Json(AuthCustodyUpdateResponse {
            ok: true,
            auth_version: 2,
        }),
    )
        .into_response()
}

pub async fn get_user_vault_envelope(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.db.get_user_vault_envelope_v2(auth.user_id) {
        Ok(envelope) => {
            (StatusCode::OK, Json(UserVaultEnvelopeV2Response { envelope })).into_response()
        }
        Err(e) => map_client_err(e),
    }
}

pub async fn put_user_vault_envelope(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UserVaultKeyEnvelopeV2Dto>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match put_user_vault_envelope_for_user(&state.db, auth.user_id, &req, now_ms) {
        Ok(saved) => (
            StatusCode::OK,
            Json(UserVaultEnvelopeV2Response {
                envelope: Some(saved),
            }),
        )
            .into_response(),
        Err(resp) => resp,
    }
}

pub async fn pull_user_vault_items(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let since_revision = match params.get("since_revision") {
        None => 0i64,
        Some(s) => match s.trim().parse::<i64>() {
            Ok(v) if v >= 0 => v,
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_since_revision",
                    "since_revision must be a non-negative integer",
                );
            }
        },
    };
    let category_filter = match params.get("category").map(String::as_str).map(str::trim) {
        None | Some("") => None,
        Some(cat) => match validate_category(cat) {
            Ok(valid) => Some(valid),
            Err(r) => return r,
        },
    };
    match state
        .db
        .pull_user_vault_items_v2(auth.user_id, since_revision, category_filter)
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(e) => map_client_err(e),
    }
}

pub async fn put_user_vault_item(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((category, item_key)): Path<(String, String)>,
    Json(req): Json<UpsertUserVaultItemV2Request>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match put_user_vault_item_for_user(&state.db, auth.user_id, &category, &item_key, &req, now_ms)
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(resp) => resp,
    }
}

pub async fn delete_user_vault_item(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((category, item_key)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let valid_category = match validate_category(&category) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let valid_key = match validate_item_key(&item_key) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let expected_revision = match params.get("expected_revision") {
        None => None,
        Some(s) => match s.trim().parse::<i64>() {
            Ok(v) if v >= 0 => Some(v),
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_expected_revision",
                    "expected_revision must be >= 0",
                );
            }
        },
    };
    let now_ms = Utc::now().timestamp_millis();
    match state.db.delete_user_vault_item(
        auth.user_id,
        valid_category,
        valid_key,
        expected_revision,
        now_ms,
    ) {
        Ok(UserVaultUpsertOutcome::Saved(resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Ok(UserVaultUpsertOutcome::Conflict { expected, current }) => err_resp(
            StatusCode::CONFLICT,
            "revision_conflict",
            &format!("expected revision {expected} does not match current revision {current}"),
        ),
        Err(e) => map_client_err(e),
    }
}

pub async fn device_sync_request(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<DeviceSyncRequestBody>,
) -> Response {
    let device_name = req.device_name.trim();
    if device_name.is_empty() || device_name.chars().count() > MAX_DEVICE_NAME_LEN {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_device_name",
            "device_name must be 1..=128 characters",
        );
    }
    let pubkey_bytes =
        match validate_x25519_pubkey_b64(&req.device_public_key_b64, "device_public_key_b64") {
            Ok(b) => b,
            Err(r) => return r,
        };
    let verification_code = compute_device_sync_verification_code(&pubkey_bytes);
    let request_id = format!("dsr_{}", Uuid::new_v4().simple());
    let now_secs = Utc::now().timestamp();
    let expires_at = now_secs + DEVICE_SYNC_TTL_SECS;

    match state.db.create_device_sync_request(
        auth.user_id,
        &request_id,
        device_name,
        req.device_public_key_b64.trim(),
        &verification_code,
        now_secs,
        expires_at,
    ) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(e) => map_client_err(e),
    }
}

pub async fn device_sync_pending(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let now_secs = Utc::now().timestamp();
    match state
        .db
        .list_pending_device_sync_requests(auth.user_id, now_secs)
    {
        Ok(items) => (
            StatusCode::OK,
            Json(PendingDeviceSyncListResponse { items }),
        )
            .into_response(),
        Err(e) => map_client_err(e),
    }
}

pub async fn device_sync_approve(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
    Json(req): Json<ApproveDeviceSyncRequest>,
) -> Response {
    if let Err(r) = validate_x25519_pubkey_b64(
        &req.approver_ephemeral_pub_b64,
        "approver_ephemeral_pub_b64",
    ) {
        return r;
    }
    if let Err(r) = decode_b64_bounded(&req.nonce_b64, "nonce_b64", 12, 12) {
        return r;
    }
    if let Err(r) = decode_b64_bounded(
        &req.encrypted_root_key_b64,
        "encrypted_root_key_b64",
        16,
        256,
    ) {
        return r;
    }

    let now_secs = Utc::now().timestamp();
    match state
        .db
        .approve_device_sync_request(auth.user_id, request_id.trim(), &req, now_secs)
    {
        Ok(DeviceSyncApproveOutcome::Approved) => (
            StatusCode::OK,
            Json(DeviceSyncActionResponse {
                ok: true,
                request_id: request_id.trim().to_string(),
                status: "approved".to_string(),
            }),
        )
            .into_response(),
        Ok(DeviceSyncApproveOutcome::NotFound) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Device sync request not found",
        ),
        Ok(DeviceSyncApproveOutcome::Forbidden) => err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Device sync request belongs to another user",
        ),
        Ok(DeviceSyncApproveOutcome::Expired) => err_resp(
            StatusCode::GONE,
            "request_expired",
            "Device sync request has expired",
        ),
        Ok(DeviceSyncApproveOutcome::InvalidState(st)) => err_resp(
            StatusCode::CONFLICT,
            "invalid_request_status",
            &format!("Device sync request is in state `{st}`, expected `pending`"),
        ),
        Err(e) => map_client_err(e),
    }
}

pub async fn device_sync_deny(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
) -> Response {
    match state
        .db
        .deny_device_sync_request(auth.user_id, request_id.trim())
    {
        Ok(DeviceSyncDenyOutcome::Denied) => (
            StatusCode::OK,
            Json(DeviceSyncActionResponse {
                ok: true,
                request_id: request_id.trim().to_string(),
                status: "denied".to_string(),
            }),
        )
            .into_response(),
        Ok(DeviceSyncDenyOutcome::NotFound) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Device sync request not found",
        ),
        Ok(DeviceSyncDenyOutcome::Forbidden) => err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Device sync request belongs to another user",
        ),
        Ok(DeviceSyncDenyOutcome::InvalidState(st)) => err_resp(
            StatusCode::CONFLICT,
            "invalid_request_status",
            &format!("Device sync request is in state `{st}` and cannot be denied"),
        ),
        Err(e) => map_client_err(e),
    }
}

pub async fn device_sync_status(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
) -> Response {
    let now_secs = Utc::now().timestamp();
    match state
        .db
        .poll_and_consume_device_sync_status(auth.user_id, request_id.trim(), now_secs)
    {
        Ok(DeviceSyncPollOutcome::Found(resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Ok(DeviceSyncPollOutcome::NotFound) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Device sync request not found",
        ),
        Ok(DeviceSyncPollOutcome::Forbidden) => err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Device sync request belongs to another user",
        ),
        Err(e) => map_client_err(e),
    }
}

/// Returns a deterministic, per-user 256-bit wrap key derived via HKDF-SHA256 from the server's
/// persistent master key (`state.computers.master_key_bytes()`) strictly for the authenticated
/// `AuthBearer` user. Enables Chrome-style automatic cross-device browser sync (`account_key_v1`)
/// for passwordless (email OTP, QR, passkey, OAuth) and restored sessions without exposing keys
/// across accounts.
pub async fn get_user_vault_account_wrap_key(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let master_key = state.computers.master_key_bytes();
    if master_key.len() < 32 {
        return err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "vault_master_key_unavailable",
            "Server persistent vault wrap master key is not initialized",
        );
    }
    let hk = Hkdf::<Sha256>::new(Some(ACCOUNT_SYNC_KEK_HKDF_SALT), master_key);
    let info = format!("fabushi-account-sync:v1|user:{}", auth.user_id.0);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    if hk.expand(info.as_bytes(), &mut *wrap_key).is_err() {
        return err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "wrap_key_derivation_failed",
            "Failed deriving account sync wrap key",
        );
    }
    let body = AccountWrapKeyResponse {
        key_version: 1,
        wrap_key_b64: BASE64_STD.encode(&*wrap_key),
    };
    (
        StatusCode::OK,
        [(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store, private"),
        )],
        Json(body),
    )
        .into_response()
}

#[cfg(test)]
mod stage1_envelope_v2_tests {
    use super::*;
    use fabushi_proto::user_vault::{
        USER_VAULT_ENVELOPE_SCHEMA_V1, UpsertUserVaultItemRequest, UserVaultKeyEnvelopeDto,
        UserVaultSyncPullResponse, is_legacy_v1_sync_pull_category,
    };

    fn seed_user(db: &ServerDatabase, uid: u64, uname: &str) -> UserId {
        db.pool()
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO users (user_id, username, first_name, account_generation, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, 'Test', 1, 1000, 1000)",
                    rusqlite::params![uid as i64, uname],
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        UserId(uid)
    }

    fn make_dual_factor_envelope_dto(generation: u32, used: bool) -> UserVaultKeyEnvelopeV2Dto {
        UserVaultKeyEnvelopeV2Dto {
            base: UserVaultKeyEnvelopeDto {
                key_version: 2,
                kdf_alg: USER_VAULT_KDF_ALG_DUAL_FACTOR_V2.to_string(),
                kdf_salt_b64: BASE64_STD.encode([0x11u8; 16]),
                kdf_m_cost_kib: 65_536,
                kdf_t_cost: 3,
                kdf_p_cost: 1,
                wrapped_root_key_b64: BASE64_STD.encode([0x22u8; DUAL_FACTOR_OUTER_WRAPPED_LEN]),
                recovery_wrapped_root_key_b64: if used {
                    None
                } else {
                    Some(BASE64_STD.encode([0x33u8; 60]))
                },
                updated_at_ms: 1000,
            },
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier: Some(USER_VAULT_TIER_0.to_string()),
            zk: Some(true),
            device_key_id: Some("dkey_abcdef0123456789".to_string()),
            recovery_generation: generation,
            recovery_used: used,
        }
    }

    #[test]
    fn tier0_and_account_key_v1_writes_return_http_403_forbidden() {
        let db = ServerDatabase::open_in_memory().expect("in-memory db");
        let user_id = seed_user(&db, 100_101, "alice_tier0");

        // 1. Envelope PUT claiming Tier-0 with `account_key_v1` -> 403 Forbidden!
        let bad_env = UserVaultKeyEnvelopeV2Dto {
            base: UserVaultKeyEnvelopeDto {
                key_version: 2,
                kdf_alg: USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1.to_string(),
                kdf_salt_b64: String::new(),
                kdf_m_cost_kib: 65_536,
                kdf_t_cost: 3,
                kdf_p_cost: 1,
                wrapped_root_key_b64: BASE64_STD.encode([0x44u8; 60]),
                recovery_wrapped_root_key_b64: Some(BASE64_STD.encode([0x55u8; 60])),
                updated_at_ms: 1000,
            },
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier: Some(USER_VAULT_TIER_0.to_string()),
            zk: Some(false),
            device_key_id: None,
            recovery_generation: 1,
            recovery_used: false,
        };
        let err = put_user_vault_envelope_for_user(&db, user_id, &bad_env, 1000)
            .expect_err("Tier-0 + account_key_v1 envelope must fail");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        // 2. Legacy v1 `account_key_v1` envelope is stored (tier=None, schema_v=1).
        let legacy_ak_env = UserVaultKeyEnvelopeV2Dto {
            tier: None,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V1,
            ..bad_env
        };
        put_user_vault_envelope_for_user(&db, user_id, &legacy_ak_env, 1100)
            .expect("legacy v1 account_key_v1 envelope allowed for non-Tier0");

        // 3. Writing Tier-0 item (`vault_payment`, `vault_env_secret`, or explicit `tier="tier0"`)
        //    under `account_key_v1` envelope MUST return HTTP 403 Forbidden!
        let item_req = UpsertUserVaultItemV2Request {
            base: UpsertUserVaultItemRequest {
                expected_revision: None,
                nonce_b64: BASE64_STD.encode([0x01u8; 12]),
                ciphertext_b64: BASE64_STD.encode([0xAAu8; 48]),
                deleted: false,
            },
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier: Some(USER_VAULT_TIER_0.to_string()),
            zk: None,
            kdf_alg: None,
        };
        for cat in [
            USER_VAULT_CATEGORY_VAULT_PAYMENT,
            USER_VAULT_CATEGORY_VAULT_ENV_SECRET,
            USER_VAULT_CATEGORY_VAULT_LOGIN,
            USER_VAULT_CATEGORY_PASSWORD,
        ] {
            let item_err =
                put_user_vault_item_for_user(&db, user_id, cat, "secret_1", &item_req, 1200)
                    .expect_err("Tier-0 write under account_key_v1 must 403");
            assert_eq!(
                item_err.status(),
                StatusCode::FORBIDDEN,
                "category `{cat}` must return 403 Forbidden under account_key_v1"
            );
        }

        // 4. Tier-2 (`vault_contact`) is allowed under `account_key_v1`.
        let tier2_req = UpsertUserVaultItemV2Request {
            tier: Some(USER_VAULT_TIER_2.to_string()),
            ..item_req
        };
        put_user_vault_item_for_user(
            &db,
            user_id,
            USER_VAULT_CATEGORY_VAULT_CONTACT,
            "addr_home",
            &tier2_req,
            1300,
        )
        .expect("Tier-2 contact allowed");
    }

    #[test]
    fn dual_factor_v2_zk_tier0_and_recovery_monotonicity_and_legacy_v1_compat() {
        let db = ServerDatabase::open_in_memory().expect("in-memory db");
        let user_id = seed_user(&db, 100_102, "bob_dual_factor");

        // 1. Upgrade/init `dual_factor_v2` Envelope v2 succeeds (`zk=true, tier=tier0, schema_v=2`).
        let env_gen1 = make_dual_factor_envelope_dto(1, false);
        let saved_env = put_user_vault_envelope_for_user(&db, user_id, &env_gen1, 2000)
            .expect("save dual_factor_v2 envelope");
        assert_eq!(saved_env.schema_v, 2);
        assert_eq!(saved_env.tier.as_deref(), Some("tier0"));
        assert_eq!(saved_env.zk, Some(true));
        assert_eq!(saved_env.recovery_generation, 1);
        assert!(!saved_env.recovery_used);

        // 2. Downgrading `dual_factor_v2` back to `account_key_v1` (e.g. from an old v1 client) -> 403 Forbidden!
        let downgrade_attempt = UserVaultKeyEnvelopeV2Dto {
            base: UserVaultKeyEnvelopeDto {
                key_version: 2,
                kdf_alg: USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1.to_string(),
                kdf_salt_b64: String::new(),
                kdf_m_cost_kib: 65_536,
                kdf_t_cost: 3,
                kdf_p_cost: 1,
                wrapped_root_key_b64: BASE64_STD.encode([0x77u8; 60]),
                recovery_wrapped_root_key_b64: None,
                updated_at_ms: 2100,
            },
            schema_v: 1,
            tier: None,
            zk: None,
            device_key_id: None,
            recovery_generation: 1,
            recovery_used: false,
        };
        let down_err = put_user_vault_envelope_for_user(&db, user_id, &downgrade_attempt, 2100)
            .expect_err("downgrade from dual_factor_v2 to account_key_v1 must 403");
        assert_eq!(down_err.status(), StatusCode::FORBIDDEN);

        // 3. Recovery code consumption & generation rotation monotonicity:
        let used_gen1 = make_dual_factor_envelope_dto(1, true);
        put_user_vault_envelope_for_user(&db, user_id, &used_gen1, 2200)
            .expect("mark recovery gen 1 used");
        // Trying to reset `recovery_used = false` at generation 1 -> 409 Conflict!
        let replay_gen1 = make_dual_factor_envelope_dto(1, false);
        assert_eq!(
            put_user_vault_envelope_for_user(&db, user_id, &replay_gen1, 2250)
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );
        // Rotating to generation 2 with `recovery_used = false` -> 200 OK; rolling back to gen 1 -> 409 Conflict!
        let fresh_gen2 = make_dual_factor_envelope_dto(2, false);
        put_user_vault_envelope_for_user(&db, user_id, &fresh_gen2, 2300)
            .expect("rotate to recovery gen 2");
        assert_eq!(
            put_user_vault_envelope_for_user(&db, user_id, &used_gen1, 2350)
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );

        // 4. Write Envelope v2 Tier-0 (`vault_payment`, `vault_env_secret`) + v1 (`password`) items,
        //    then verify old v1 client deserializes response, skips unknown categories, writes its own
        //    v1 item (`browser_history`), and leaves all Envelope v2 items intact (neither overwritten nor deleted)!
        let mk_item = |tier: &str, ct_byte: u8| UpsertUserVaultItemV2Request {
            base: UpsertUserVaultItemRequest {
                expected_revision: None,
                nonce_b64: BASE64_STD.encode([ct_byte; 12]),
                ciphertext_b64: BASE64_STD.encode([ct_byte; 40]),
                deleted: false,
            },
            schema_v: 2,
            tier: Some(tier.to_string()),
            zk: Some(true),
            kdf_alg: Some(USER_VAULT_KDF_ALG_DUAL_FACTOR_V2.to_string()),
        };
        put_user_vault_item_for_user(
            &db,
            user_id,
            USER_VAULT_CATEGORY_PASSWORD,
            "cred_gh",
            &mk_item("tier0", 0x10),
            3000,
        )
        .expect("put password");
        put_user_vault_item_for_user(
            &db,
            user_id,
            USER_VAULT_CATEGORY_VAULT_PAYMENT,
            "card_main",
            &mk_item("tier0", 0x20),
            3100,
        )
        .expect("put vault_payment");
        put_user_vault_item_for_user(
            &db,
            user_id,
            USER_VAULT_CATEGORY_VAULT_ENV_SECRET,
            "env_openai",
            &mk_item("tier0", 0x30),
            3200,
        )
        .expect("put vault_env_secret");

        // Simulate raw wire JSON returned by `GET /api/v1/user-vault/items` to an old v1 client:
        let v2_pull = db
            .pull_user_vault_items_v2(user_id, 0, None)
            .expect("server pull v2");
        assert_eq!(v2_pull.latest_revision, 3);
        assert_eq!(v2_pull.items.len(), 3);
        let wire_json = serde_json::to_string(&v2_pull).unwrap();
        let mut legacy_pull: UserVaultSyncPullResponse =
            serde_json::from_str(&wire_json).expect("v1 client parses v2 wire JSON");
        let max_rev = legacy_pull.items.iter().map(|i| i.revision).max().unwrap_or(0);
        legacy_pull.latest_revision = legacy_pull.latest_revision.max(max_rev);
        legacy_pull
            .items
            .retain(|item| is_legacy_v1_sync_pull_category(&item.category));
        assert_eq!(legacy_pull.latest_revision, 3);
        assert_eq!(legacy_pull.items.len(), 1);
        assert_eq!(legacy_pull.items[0].category, "password");

        // Old v1 client pushes a known v1 item (`browser_history`) -> v2 items remain completely untouched!
        let v1_hist = UpsertUserVaultItemV2Request::from(UpsertUserVaultItemRequest {
            expected_revision: None,
            nonce_b64: BASE64_STD.encode([0x40u8; 12]),
            ciphertext_b64: BASE64_STD.encode([0x40u8; 32]),
            deleted: false,
        });
        put_user_vault_item_for_user(
            &db,
            user_id,
            USER_VAULT_CATEGORY_BROWSER_HISTORY,
            "browser_history_v1",
            &v1_hist,
            3300,
        )
        .expect("v1 history put");

        let after = db.pull_user_vault_items_v2(user_id, 0, None).unwrap();
        assert_eq!(after.items.len(), 4);
        let payment = after
            .items
            .iter()
            .find(|i| i.category == USER_VAULT_CATEGORY_VAULT_PAYMENT)
            .expect("vault_payment intact");
        assert!(!payment.deleted);
        assert_eq!(payment.revision, 2);
        assert_eq!(payment.schema_v, 2);
        assert_eq!(payment.tier.as_deref(), Some("tier0"));
        assert_eq!(payment.zk, Some(true));

        let env_sec = after
            .items
            .iter()
            .find(|i| i.category == USER_VAULT_CATEGORY_VAULT_ENV_SECRET)
            .expect("vault_env_secret intact");
        assert!(!env_sec.deleted);
        assert_eq!(env_sec.revision, 3);
        assert_eq!(env_sec.schema_v, 2);
    }
}
