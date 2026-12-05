//! Encrypted V51 `provider_credentials` storage using HKDF-SHA256 key derivation
//! and ChaCha20-Poly1305 AEAD with per-credential random 12-byte nonces and
//! tenant/credential AAD binding (`user_id|credential_id|integration_id`).

use std::collections::BTreeMap;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use chrono::Utc;
use fabushi_harness::gateway::oauth::{
    ConnectionKind, CredentialValue, IntegrationConnection, canonical_integration_id,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::UserId;
use hkdf::Hkdf;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::db::{ServerDatabase, SqliteResultExt};
use crate::server::AppState;

const PAYLOAD_VERSION_V1: u8 = 0x01;
const NONCE_LEN: usize = 12;
const HKDF_SALT: &[u8] = b"fabushi-provider-credentials-aead-salt-v1";
const HKDF_INFO: &[u8] = b"gpui-telegram:provider_credentials:chacha20poly1305:v1";

/// Redacted public credential metadata returned by REST APIs.
/// Never contains `access_token`, `refresh_token`, `api_key`, `dpop_key_pkcs8_b64`,
/// or `encrypted_payload`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialSummary {
    pub id: String,
    pub credential_id: String,
    pub integration_id: String,
    pub label: String,
    pub value_kind: String,
    pub method_id: String,
    pub active: bool,
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub has_refresh_token: bool,
    #[serde(default)]
    pub has_dpop_key: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl CredentialSummary {
    pub fn to_integration_connection(&self) -> IntegrationConnection {
        let now_ms = Utc::now().timestamp_millis();
        let expired_without_refresh = self
            .expires_at_ms
            .is_some_and(|exp| exp > 0 && exp <= now_ms && !self.has_refresh_token);
        IntegrationConnection {
            kind: ConnectionKind::Credential,
            credential_id: Some(self.credential_id.clone()),
            label: self.label.clone(),
            method_id: Some(self.method_id.clone()),
            active: self.active,
            needs_auth: expired_without_refresh,
            env_var: None,
            created_at_ms: Some(self.created_at_ms),
            updated_at_ms: Some(self.updated_at_ms),
        }
    }
}

/// Full decrypted row used strictly inside authenticated server handlers
/// (remote revocation, authenticated user-scoped export, secret updates).
#[derive(Debug, Clone)]
pub struct DecryptedCredential {
    pub summary: CredentialSummary,
    pub value: CredentialValue,
}

#[derive(Debug, Clone)]
pub struct InsertCredentialInput {
    pub credential_id: Option<String>,
    pub user_id: UserId,
    pub integration_id: String,
    pub label: String,
    pub method_id: String,
    pub value: CredentialValue,
    pub metadata: BTreeMap<String, Value>,
    pub activate: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCredentialInput {
    pub label: Option<String>,
    pub metadata: Option<BTreeMap<String, Value>>,
    pub value: Option<CredentialValue>,
    pub activate: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCredentialOutcome {
    pub deleted_credential_id: String,
    pub integration_id: String,
    pub was_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_active_credential_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImportCredentialItem {
    pub credential_id: Option<String>,
    pub integration_id: String,
    pub label: String,
    pub method_id: String,
    pub active: bool,
    pub value: CredentialValue,
    pub metadata: BTreeMap<String, Value>,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportBatchOutcome {
    pub imported: Vec<CredentialSummary>,
    pub imported_ids: Vec<String>,
    pub skipped_ids: Vec<String>,
    pub imported_count: usize,
    pub skipped_count: usize,
}

/// Derives a dedicated 32-byte ChaCha20-Poly1305 encryption key from `AppState`'s
/// server secret material via HKDF-SHA256. Never uses hardcoded zero keys.
pub fn derive_credential_key(state: &AppState) -> Result<Zeroizing<[u8; 32]>> {
    let ikm: &[u8; 32] = if state.kdf_fake_salt_secret.iter().any(|&b| b != 0) {
        &state.kdf_fake_salt_secret
    } else if state.action_approval_secret.iter().any(|&b| b != 0) {
        &state.action_approval_secret
    } else {
        return Err(TelegramError::Internal(
            "server key material is uninitialized".to_string(),
        ));
    };
    let hkdf = Hkdf::<Sha256>::new(Some(HKDF_SALT), ikm);
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf.expand(HKDF_INFO, key.as_mut())
        .map_err(|e| TelegramError::Internal(format!("HKDF key derivation failed: {e}")))?;
    Ok(key)
}

fn build_aad(user_id: UserId, credential_id: &str, integration_id: &str) -> Vec<u8> {
    format!(
        "provider_credential:v1|{}|{credential_id}|{integration_id}",
        user_id.0
    )
    .into_bytes()
}

pub fn encrypt_credential_value(
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
    integration_id: &str,
    value: &CredentialValue,
) -> Result<Vec<u8>> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(value)
            .map_err(|e| TelegramError::Internal(format!("credential serialize error: {e}")))?,
    );
    let mut nonce_bytes = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| TelegramError::Internal(format!("CSPRNG nonce generation failed: {e}")))?;
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| TelegramError::Internal(format!("cipher init failed: {e}")))?;
    let aad = build_aad(user_id, credential_id, integration_id);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: aad.as_slice(),
            },
        )
        .map_err(|_| TelegramError::Internal("credential AEAD encryption failed".to_string()))?;

    let mut blob = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    blob.push(PAYLOAD_VERSION_V1);
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

pub fn decrypt_credential_value(
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
    integration_id: &str,
    blob: &[u8],
) -> Result<CredentialValue> {
    if blob.len() <= 1 + NONCE_LEN {
        return Err(TelegramError::Database(
            "corrupted encrypted_payload: too short".to_string(),
        ));
    }
    if blob[0] != PAYLOAD_VERSION_V1 {
        return Err(TelegramError::Database(format!(
            "unsupported encrypted_payload version {}",
            blob[0]
        )));
    }
    let nonce = Nonce::from_slice(&blob[1..1 + NONCE_LEN]);
    let ciphertext = &blob[1 + NONCE_LEN..];
    let aad = build_aad(user_id, credential_id, integration_id);
    let cipher = ChaCha20Poly1305::new_from_slice(key)
        .map_err(|e| TelegramError::Internal(format!("cipher init failed: {e}")))?;
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: aad.as_slice(),
                },
            )
            .map_err(|_| {
                TelegramError::Database(
                    "credential AEAD decryption or AAD verification failed".to_string(),
                )
            })?,
    );
    serde_json::from_slice(&plaintext)
        .map_err(|e| TelegramError::Database(format!("invalid decrypted credential JSON: {e}")))
}

pub(super) struct RawCredentialRow {
    pub(super) credential_id: String,
    pub(super) user_id: UserId,
    pub(super) integration_id: String,
    pub(super) label: String,
    pub(super) value_kind: String,
    pub(super) method_id: String,
    pub(super) encrypted_payload: Vec<u8>,
    pub(super) metadata_json: String,
    pub(super) active: bool,
    pub(super) created_at_ms: i64,
    pub(super) updated_at_ms: i64,
}

pub(super) fn read_raw_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawCredentialRow> {
    Ok(RawCredentialRow {
        credential_id: row.get(0)?,
        user_id: UserId(row.get::<_, i64>(1)? as u64),
        integration_id: row.get(2)?,
        label: row.get(3)?,
        value_kind: row.get(4)?,
        method_id: row.get(5)?,
        encrypted_payload: row.get(6)?,
        metadata_json: row.get(7)?,
        active: row.get::<_, i64>(8)? != 0,
        created_at_ms: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

pub(super) fn parse_metadata_json(raw: &str) -> BTreeMap<String, Value> {
    serde_json::from_str::<BTreeMap<String, Value>>(raw).unwrap_or_default()
}

pub(super) fn build_summary(
    raw: &RawCredentialRow,
    value: Option<&CredentialValue>,
) -> CredentialSummary {
    let metadata = parse_metadata_json(&raw.metadata_json);
    let (email, account_id, expires_at_ms, has_refresh_token, has_dpop_key) = match value {
        Some(CredentialValue::OAuth {
            refresh_token,
            expires_at_ms,
            account_id,
            email,
            dpop_key_pkcs8_b64,
            ..
        }) => (
            email.clone(),
            account_id.clone(),
            *expires_at_ms,
            refresh_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            dpop_key_pkcs8_b64
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        ),
        _ => (None, None, None, false, false),
    };
    CredentialSummary {
        id: raw.credential_id.clone(),
        credential_id: raw.credential_id.clone(),
        integration_id: raw.integration_id.clone(),
        label: raw.label.clone(),
        value_kind: raw.value_kind.clone(),
        method_id: raw.method_id.clone(),
        active: raw.active,
        metadata,
        email,
        account_id,
        expires_at_ms,
        has_refresh_token,
        has_dpop_key,
        created_at_ms: raw.created_at_ms,
        updated_at_ms: raw.updated_at_ms,
    }
}

pub fn normalize_stored_integration_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        fabushi_harness::gateway::oauth::normalize_wellknown_origin(trimmed)
            .unwrap_or_else(|_| trimmed.to_string())
    } else {
        canonical_integration_id(trimmed).to_ascii_lowercase()
    }
}

pub(super) fn value_fingerprint(
    integration_id: &str,
    method_id: &str,
    value: &CredentialValue,
) -> String {
    let canonical = serde_json::to_vec(value).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(integration_id.as_bytes());
    hasher.update(b"|");
    hasher.update(method_id.as_bytes());
    hasher.update(b"|");
    hasher.update(&canonical);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

pub fn insert_credential(
    db: &ServerDatabase,
    key: &[u8; 32],
    input: InsertCredentialInput,
) -> Result<CredentialSummary> {
    let now_ms = Utc::now().timestamp_millis();
    let credential_id = input
        .credential_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("cred_{}", uuid::Uuid::new_v4().simple()));
    let integration_id = normalize_stored_integration_id(&input.integration_id);
    let label = if input.label.trim().is_empty() {
        format!("{integration_id} ({})", input.method_id)
    } else {
        input.label.trim().to_string()
    };
    let value_kind = input.value.kind_str().to_string();
    let encrypted_payload = encrypt_credential_value(
        key,
        input.user_id,
        &credential_id,
        &integration_id,
        &input.value,
    )?;
    let metadata_json = serde_json::to_string(&input.metadata)
        .map_err(|e| TelegramError::Validation(format!("invalid metadata JSON: {e}")))?;

    let active = db.pool().with_transaction(|tx| {
        let existing_count: i64 = tx.query_row(
                "SELECT COUNT(1) FROM provider_credentials WHERE user_id = ?1 AND integration_id = ?2",
                params![input.user_id.0 as i64, &integration_id],
                |r| r.get(0),
            ).map_db()?;
        let should_activate = input.activate == Some(true) || existing_count == 0;
        if should_activate {
            tx.execute(
                "UPDATE provider_credentials SET active = 0, updated_at_ms = ?1 \
                 WHERE user_id = ?2 AND integration_id = ?3 AND active != 0",
                params![now_ms, input.user_id.0 as i64, &integration_id],
            ).map_db()?;
        }
        tx.execute(
            "INSERT INTO provider_credentials (
                credential_id, user_id, integration_id, label, value_kind, method_id,
                encrypted_payload, metadata_json, active, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                &credential_id,
                input.user_id.0 as i64,
                &integration_id,
                &label,
                &value_kind,
                &input.method_id,
                &encrypted_payload,
                &metadata_json,
                if should_activate { 1i64 } else { 0i64 },
                now_ms,
                now_ms,
            ],
        ).map_db()?;
        Ok(should_activate)
    })?;

    let raw = RawCredentialRow {
        credential_id,
        user_id: input.user_id,
        integration_id,
        label,
        value_kind,
        method_id: input.method_id,
        encrypted_payload,
        metadata_json,
        active,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    Ok(build_summary(&raw, Some(&input.value)))
}

pub(super) const SELECT_CRED_COLS: &str = "credential_id, user_id, integration_id, label, value_kind, \
    method_id, encrypted_payload, metadata_json, active, created_at_ms, updated_at_ms";

pub(super) fn load_raw_rows(
    db: &ServerDatabase,
    user_id: UserId,
    integration_id: Option<&str>,
) -> Result<Vec<RawCredentialRow>> {
    let normalized = integration_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_stored_integration_id);
    db.pool().with_reader(|conn| {
        if let Some(ref int_id) = normalized {
            let sql = format!(
                "SELECT {SELECT_CRED_COLS} FROM provider_credentials \
                 WHERE user_id = ?1 AND integration_id = ?2 \
                 ORDER BY active DESC, created_at_ms DESC, credential_id DESC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![user_id.0 as i64, int_id], read_raw_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        } else {
            let sql = format!(
                "SELECT {SELECT_CRED_COLS} FROM provider_credentials \
                 WHERE user_id = ?1 \
                 ORDER BY active DESC, created_at_ms DESC, credential_id DESC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![user_id.0 as i64], read_raw_row)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        }
    })
}

pub fn list_credentials(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    integration_id: Option<&str>,
) -> Result<Vec<CredentialSummary>> {
    let rows = load_raw_rows(db, user_id, integration_id)?;
    let mut out = Vec::with_capacity(rows.len());
    for raw in rows {
        let decrypted = decrypt_credential_value(
            key,
            raw.user_id,
            &raw.credential_id,
            &raw.integration_id,
            &raw.encrypted_payload,
        )
        .ok();
        out.push(build_summary(&raw, decrypted.as_ref()));
    }
    Ok(out)
}

pub fn get_credential_decrypted(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
) -> Result<Option<DecryptedCredential>> {
    let raw_opt = db.pool().with_reader(|conn| {
        let sql = format!(
            "SELECT {SELECT_CRED_COLS} FROM provider_credentials \
             WHERE credential_id = ?1 AND user_id = ?2"
        );
        conn.query_row(&sql, params![credential_id, user_id.0 as i64], read_raw_row)
            .optional()
            .map_db()
    })?;
    let Some(raw) = raw_opt else {
        return Ok(None);
    };
    let value = decrypt_credential_value(
        key,
        raw.user_id,
        &raw.credential_id,
        &raw.integration_id,
        &raw.encrypted_payload,
    )?;
    let summary = build_summary(&raw, Some(&value));
    Ok(Some(DecryptedCredential { summary, value }))
}

pub fn get_credential_summary(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
) -> Result<Option<CredentialSummary>> {
    Ok(get_credential_decrypted(db, key, user_id, credential_id)?.map(|d| d.summary))
}

pub fn update_credential(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
    input: UpdateCredentialInput,
) -> Result<Option<CredentialSummary>> {
    let now_ms = Utc::now().timestamp_millis();
    db.pool().with_transaction(|tx| {
        let sql = format!(
            "SELECT {SELECT_CRED_COLS} FROM provider_credentials \
             WHERE credential_id = ?1 AND user_id = ?2"
        );
        let Some(mut raw) = tx
            .query_row(&sql, params![credential_id, user_id.0 as i64], read_raw_row)
            .optional()
            .map_db()?
        else {
            return Ok(None);
        };

        if let Some(new_label) = input.label {
            let trimmed = new_label.trim();
            if trimmed.is_empty() {
                return Err(TelegramError::Validation(
                    "credential label cannot be empty".to_string(),
                ));
            }
            raw.label = trimmed.to_string();
        }
        if let Some(meta_patch) = input.metadata {
            let mut merged = parse_metadata_json(&raw.metadata_json);
            for (k, v) in meta_patch {
                if v.is_null() {
                    merged.remove(&k);
                } else {
                    merged.insert(k, v);
                }
            }
            raw.metadata_json = serde_json::to_string(&merged)
                .map_err(|e| TelegramError::Validation(format!("invalid metadata: {e}")))?;
        }
        let updated_val = if let Some(new_val) = input.value {
            raw.value_kind = new_val.kind_str().to_string();
            raw.encrypted_payload = encrypt_credential_value(
                key,
                user_id,
                &raw.credential_id,
                &raw.integration_id,
                &new_val,
            )?;
            Some(new_val)
        } else {
            decrypt_credential_value(
                key,
                raw.user_id,
                &raw.credential_id,
                &raw.integration_id,
                &raw.encrypted_payload,
            )
            .ok()
        };

        if input.activate == Some(true) {
            tx.execute(
                "UPDATE provider_credentials SET active = 0, updated_at_ms = ?1 \
                 WHERE user_id = ?2 AND integration_id = ?3 AND credential_id != ?4",
                params![
                    now_ms,
                    user_id.0 as i64,
                    &raw.integration_id,
                    &raw.credential_id
                ],
            )
            .map_db()?;
            raw.active = true;
        }
        raw.updated_at_ms = now_ms;

        tx.execute(
            "UPDATE provider_credentials \
             SET label = ?1, value_kind = ?2, encrypted_payload = ?3, \
                 metadata_json = ?4, active = ?5, updated_at_ms = ?6 \
             WHERE credential_id = ?7 AND user_id = ?8",
            params![
                &raw.label,
                &raw.value_kind,
                &raw.encrypted_payload,
                &raw.metadata_json,
                if raw.active { 1i64 } else { 0i64 },
                raw.updated_at_ms,
                &raw.credential_id,
                user_id.0 as i64,
            ],
        )
        .map_db()?;

        Ok(Some(build_summary(&raw, updated_val.as_ref())))
    })
}

pub fn activate_credential(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    credential_id: &str,
) -> Result<Option<CredentialSummary>> {
    let now_ms = Utc::now().timestamp_millis();
    db.pool().with_transaction(|tx| {
        let sql = format!(
            "SELECT {SELECT_CRED_COLS} FROM provider_credentials \
             WHERE credential_id = ?1 AND user_id = ?2"
        );
        let Some(mut raw) = tx
            .query_row(&sql, params![credential_id, user_id.0 as i64], read_raw_row)
            .optional()
            .map_db()?
        else {
            return Ok(None);
        };

        tx.execute(
            "UPDATE provider_credentials SET active = 0, updated_at_ms = ?1 \
             WHERE user_id = ?2 AND integration_id = ?3 AND credential_id != ?4",
            params![
                now_ms,
                user_id.0 as i64,
                &raw.integration_id,
                &raw.credential_id
            ],
        )
        .map_db()?;
        tx.execute(
            "UPDATE provider_credentials SET active = 1, updated_at_ms = ?1 \
             WHERE user_id = ?2 AND credential_id = ?3",
            params![now_ms, user_id.0 as i64, &raw.credential_id],
        )
        .map_db()?;

        raw.active = true;
        raw.updated_at_ms = now_ms;
        let decrypted = decrypt_credential_value(
            key,
            raw.user_id,
            &raw.credential_id,
            &raw.integration_id,
            &raw.encrypted_payload,
        )
        .ok();
        Ok(Some(build_summary(&raw, decrypted.as_ref())))
    })
}

pub fn delete_credential(
    db: &ServerDatabase,
    user_id: UserId,
    credential_id: &str,
) -> Result<Option<DeleteCredentialOutcome>> {
    let now_ms = Utc::now().timestamp_millis();
    db.pool().with_transaction(|tx| {
        let existing: Option<(String, i64)> = tx
            .query_row(
                "SELECT integration_id, active FROM provider_credentials \
                 WHERE credential_id = ?1 AND user_id = ?2",
                params![credential_id, user_id.0 as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_db()?;
        let Some((integration_id, active_flag)) = existing else {
            return Ok(None);
        };
        let was_active = active_flag != 0;

        tx.execute(
            "DELETE FROM provider_credentials WHERE credential_id = ?1 AND user_id = ?2",
            params![credential_id, user_id.0 as i64],
        )
        .map_db()?;

        let fallback_active_credential_id = if was_active {
            let next_id: Option<String> = tx
                .query_row(
                    "SELECT credential_id FROM provider_credentials \
                     WHERE user_id = ?1 AND integration_id = ?2 \
                     ORDER BY created_at_ms DESC, updated_at_ms DESC, credential_id DESC LIMIT 1",
                    params![user_id.0 as i64, &integration_id],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(ref fid) = next_id {
                tx.execute(
                    "UPDATE provider_credentials SET active = 1, updated_at_ms = ?1 \
                     WHERE user_id = ?2 AND credential_id = ?3",
                    params![now_ms, user_id.0 as i64, fid],
                )
                .map_db()?;
            }
            next_id
        } else {
            None
        };

        Ok(Some(DeleteCredentialOutcome {
            deleted_credential_id: credential_id.to_string(),
            integration_id,
            was_active,
            fallback_active_credential_id,
        }))
    })
}

pub use super::store_import::{export_user_credentials, import_credentials_batch};
