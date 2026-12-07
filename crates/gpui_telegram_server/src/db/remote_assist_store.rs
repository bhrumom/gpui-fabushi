use crate::db::computer_store::{
    decrypt_computer_secret, encrypt_computer_secret, resolve_computer_master_key_strict,
};
use crate::db::mcp_oauth_store::{ct_str_eq, random_hex, sha256_hex};
use crate::db::{ServerDatabase, SqliteResultExt};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use gpui_telegram_core::error::{Result, TelegramError};
use hmac::{Hmac, Mac};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

pub const ASSIST_TEMP_CODE_TTL_MS: i64 = 15 * 60_000; // 15 minutes
pub const ASSIST_LOCKOUT_MS: i64 = 5 * 60_000; // 5 minutes
pub const ASSIST_MAX_FAILED_ATTEMPTS: i64 = 5;
pub const ASSIST_RELAY_TOKEN_DEFAULT_TTL_MS: i64 = 60 * 60_000; // 1 hour
pub const REMOTE_SESSION_IDLE_TTL_MS: i64 = 5 * 60_000; // 5 minutes

const ASSIST_TEMP_CODE_ENC_PREFIX: &str = "enc_v1$";

type HmacSha256 = Hmac<Sha256>;

fn encrypt_assist_temp_code(owner_user_id: u64, plaintext: &str) -> Result<String> {
    let master = resolve_computer_master_key_strict(None)?;
    let (ct, nonce) = encrypt_computer_secret(&master, owner_user_id, plaintext)?;
    Ok(format!(
        "{ASSIST_TEMP_CODE_ENC_PREFIX}{}${}",
        BASE64_STANDARD.encode(nonce),
        BASE64_STANDARD.encode(ct),
    ))
}

/// Decrypts a stored `temp_code` column value. Returns `(plaintext_opt, was_legacy_plaintext)`.
fn decrypt_assist_temp_code(owner_user_id: u64, stored: Option<String>) -> (Option<String>, bool) {
    let Some(raw) = stored else {
        return (None, false);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, false);
    }
    if let Some(rest) = trimmed.strip_prefix(ASSIST_TEMP_CODE_ENC_PREFIX) {
        let Some((nonce_b64, ct_b64)) = rest.split_once('$') else {
            return (None, false);
        };
        let (Ok(nonce), Ok(ct)) = (
            BASE64_STANDARD.decode(nonce_b64.trim()),
            BASE64_STANDARD.decode(ct_b64.trim()),
        ) else {
            return (None, false);
        };
        let Ok(master) = resolve_computer_master_key_strict(None) else {
            return (None, false);
        };
        let Ok(plain) = decrypt_computer_secret(&master, owner_user_id, &ct, &nonce) else {
            return (None, false);
        };
        (Some(plain.to_string()), false)
    } else {
        // Legacy pre-encryption plaintext row: readable so caller can still view/migrate it.
        (Some(trimmed.to_string()), true)
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Computes a salted HMAC-SHA256 digest of a remote assist access code (`hmac256$<salt>$<hex>`).
pub fn hash_assist_code(salt: &str, code: &str) -> String {
    let key = format!("fabushi-assist-code-v2|{salt}");
    let mut mac = HmacSha256::new_from_slice(key.as_bytes())
        .expect("HMAC-SHA256 accepts keys of any length");
    mac.update(code.as_bytes());
    let digest = encode_hex_lower(&mac.finalize().into_bytes());
    format!("hmac256${salt}${digest}")
}

/// Verifies a candidate assist code against a stored salted HMAC-SHA256 digest
/// (with read-only fallback for legacy pre-V57 plain SHA-256 digests).
pub fn verify_assist_code_hash(
    stored_hash: &str,
    stored_salt: Option<&str>,
    candidate_code: &str,
) -> bool {
    if stored_hash.is_empty() || candidate_code.is_empty() {
        return false;
    }
    if let Some(rest) = stored_hash.strip_prefix("hmac256$") {
        if let Some((embedded_salt, _)) = rest.split_once('$') {
            let salt = stored_salt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(embedded_salt);
            let expected = hash_assist_code(salt, candidate_code);
            return ct_str_eq(&expected, stored_hash);
        }
        return false;
    }
    // Legacy V40 fallback (read-only)
    let legacy_candidate = sha256_hex(candidate_code);
    ct_str_eq(&legacy_candidate, stored_hash)
}

pub const MIGRATION_V40_REMOTE_ASSIST: &str = r#"
CREATE TABLE IF NOT EXISTS remote_assist_devices (
    user_id INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    assist_id TEXT NOT NULL UNIQUE,
    allow_assist INTEGER NOT NULL DEFAULT 1,
    code_mode TEXT NOT NULL DEFAULT 'temporary',
    code_hash TEXT NOT NULL DEFAULT '',
    temp_code TEXT,
    failed_attempts INTEGER NOT NULL DEFAULT 0,
    locked_until_ms INTEGER,
    expires_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, device_id)
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_remote_assist_id ON remote_assist_devices(assist_id);

CREATE TABLE IF NOT EXISTS remote_sessions (
    session_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    controller_user_id INTEGER,
    controller_kind TEXT NOT NULL,
    controller_name TEXT NOT NULL,
    controller_platform TEXT NOT NULL DEFAULT '',
    controller_id TEXT NOT NULL DEFAULT '',
    target_node_id TEXT NOT NULL,
    target_device_id TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL DEFAULT 'desktop',
    active_tool TEXT,
    relay_mode TEXT NOT NULL DEFAULT 'http_fallback',
    rtt_ms INTEGER,
    fps INTEGER,
    temp_relay_token_hash TEXT,
    started_at_ms INTEGER NOT NULL,
    last_activity_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    end_reason TEXT
) STRICT;
CREATE INDEX IF NOT EXISTS idx_remote_sessions_owner_active ON remote_sessions(owner_user_id, ended_at_ms, started_at_ms DESC);
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAssistDeviceRecord {
    pub user_id: u64,
    pub device_id: String,
    pub assist_id: String,
    pub allow_assist: bool,
    pub code_mode: String,
    pub code_hash: String,
    pub code_salt: Option<String>,
    pub temp_code: Option<String>,
    pub failed_attempts: i64,
    pub locked_until_ms: Option<i64>,
    pub expires_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteSessionRecord {
    pub session_id: String,
    pub owner_user_id: u64,
    pub controller_user_id: Option<u64>,
    pub controller_kind: String,
    pub controller_name: String,
    pub controller_platform: String,
    pub controller_id: String,
    pub target_node_id: String,
    pub target_device_id: String,
    pub mode: String,
    pub active_tool: Option<String>,
    pub relay_mode: String,
    pub rtt_ms: Option<u32>,
    pub fps: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub packet_loss_pct: Option<f32>,
    pub codec: Option<String>,
    pub consent_status: String,
    pub permissions_json: String,
    pub temp_relay_token_hash: Option<String>,
    pub token_expires_at_ms: Option<i64>,
    pub family_id: Option<String>,
    pub started_at_ms: i64,
    pub last_activity_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub end_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistVerifyOutcome {
    Authorized(RemoteAssistDeviceRecord),
    NotFound,
    AssistDisabled,
    CodeExpired,
    InvalidCode {
        remaining_attempts: u32,
        locked_until_ms: Option<i64>,
    },
    RateLimited {
        locked_until_ms: i64,
    },
}

pub fn normalize_assist_id(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Validates a custom remote assist code: 8..=16 ASCII alphanumeric with at least one letter and one digit.
pub fn is_valid_custom_assist_code(code: &str) -> bool {
    let trimmed = code.trim();
    let len = trimmed.len();
    if !(8..=16).contains(&len) {
        return false;
    }
    let mut has_letter = false;
    let mut has_digit = false;
    for b in trimmed.bytes() {
        if b.is_ascii_alphabetic() {
            has_letter = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        } else {
            return false;
        }
    }
    has_letter && has_digit
}

pub fn generate_9_digit_assist_id() -> String {
    let mut bytes = [0u8; 8];
    if getrandom::getrandom(&mut bytes).is_err() {
        let u = uuid::Uuid::new_v4();
        bytes.copy_from_slice(&u.as_bytes()[..8]);
    }
    let num = u64::from_le_bytes(bytes);
    let nine_digits = 100_000_000 + (num % 900_000_000);
    format!("{nine_digits:09}")
}

pub fn generate_temp_assist_code() -> String {
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz";
    const DIGITS: &[u8] = b"23456789";
    const ALL: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
    let mut raw = [0u8; 10];
    if getrandom::getrandom(&mut raw).is_err() {
        let u = uuid::Uuid::new_v4();
        raw.copy_from_slice(&u.as_bytes()[..10]);
    }
    let mut chars = Vec::with_capacity(8);
    chars.push(LETTERS[(raw[0] as usize) % LETTERS.len()]);
    chars.push(DIGITS[(raw[1] as usize) % DIGITS.len()]);
    for &b in &raw[2..8] {
        chars.push(ALL[(b as usize) % ALL.len()]);
    }
    // Deterministically mix positions using remaining random bytes so letter/digit aren't always first.
    for i in (1..chars.len()).rev() {
        let j = (raw[8 + (i % 2)] as usize + i * 7) % (i + 1);
        chars.swap(i, j);
    }
    String::from_utf8(chars).unwrap_or_else(|_| "Fabu2026".to_string())
}

const SELECT_ASSIST_COLS: &str = r#"
    user_id, device_id, assist_id, allow_assist, code_mode, code_hash,
    temp_code, failed_attempts, locked_until_ms, expires_at_ms,
    created_at_ms, updated_at_ms, code_salt
"#;

const SELECT_SESSION_COLS: &str = r#"
    session_id, owner_user_id, controller_user_id, controller_kind,
    controller_name, controller_platform, controller_id, target_node_id,
    target_device_id, mode, active_tool, relay_mode, rtt_ms, fps,
    temp_relay_token_hash, started_at_ms, last_activity_ms,
    ended_at_ms, end_reason, consent_status, permissions_json,
    bitrate_kbps, packet_loss_pct, codec, token_expires_at_ms, family_id
"#;

fn map_assist_row_with_meta(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<(RemoteAssistDeviceRecord, bool)> {
    let user_id = r.get::<_, i64>(0)?.max(0) as u64;
    let raw_temp: Option<String> = r.get(6)?;
    let (temp_code, temp_was_plaintext) = decrypt_assist_temp_code(user_id, raw_temp);
    Ok((
        RemoteAssistDeviceRecord {
            user_id,
            device_id: r.get(1)?,
            assist_id: r.get(2)?,
            allow_assist: r.get::<_, i64>(3)? != 0,
            code_mode: r.get(4)?,
            code_hash: r.get(5)?,
            temp_code,
            failed_attempts: r.get(7)?,
            locked_until_ms: r.get(8)?,
            expires_at_ms: r.get(9)?,
            created_at_ms: r.get(10)?,
            updated_at_ms: r.get(11)?,
            code_salt: r.get(12)?,
        },
        temp_was_plaintext,
    ))
}

fn map_assist_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RemoteAssistDeviceRecord> {
    map_assist_row_with_meta(r).map(|(rec, _)| rec)
}

fn map_remote_session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RemoteSessionRecord> {
    Ok(RemoteSessionRecord {
        session_id: r.get(0)?,
        owner_user_id: r.get::<_, i64>(1)?.max(0) as u64,
        controller_user_id: r.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64),
        controller_kind: r.get(3)?,
        controller_name: r.get(4)?,
        controller_platform: r.get(5)?,
        controller_id: r.get(6)?,
        target_node_id: r.get(7)?,
        target_device_id: r.get(8)?,
        mode: r.get(9)?,
        active_tool: r.get(10)?,
        relay_mode: r.get(11)?,
        rtt_ms: r
            .get::<_, Option<i64>>(12)?
            .and_then(|v| u32::try_from(v).ok()),
        fps: r
            .get::<_, Option<i64>>(13)?
            .and_then(|v| u32::try_from(v).ok()),
        temp_relay_token_hash: r.get(14)?,
        started_at_ms: r.get(15)?,
        last_activity_ms: r.get(16)?,
        ended_at_ms: r.get(17)?,
        end_reason: r.get(18)?,
        consent_status: r
            .get::<_, Option<String>>(19)?
            .unwrap_or_else(|| "approved".to_string()),
        permissions_json: r
            .get::<_, Option<String>>(20)?
            .unwrap_or_else(|| "{}".to_string()),
        bitrate_kbps: r
            .get::<_, Option<i64>>(21)?
            .and_then(|v| u32::try_from(v).ok()),
        packet_loss_pct: r.get::<_, Option<f64>>(22)?.map(|v| v as f32),
        codec: r.get(23)?,
        token_expires_at_ms: r.get(24)?,
        family_id: r.get(25)?,
    })
}

impl ServerDatabase {
    pub fn get_or_init_assist_device(
        &self,
        user_id: u64,
        device_id: &str,
        now_ms: i64,
    ) -> Result<RemoteAssistDeviceRecord> {
        let dev = device_id.trim();
        let dev = if dev.is_empty() { "default" } else { dev };
        self.pool.with_transaction(|tx| {
            let select_sql = format!(
                "SELECT {SELECT_ASSIST_COLS} FROM remote_assist_devices WHERE user_id = ?1 AND device_id = ?2 LIMIT 1"
            );
            let existing: Option<(RemoteAssistDeviceRecord, bool)> = tx
                .query_row(
                    &select_sql,
                    params![user_id as i64, dev],
                    map_assist_row_with_meta,
                )
                .optional()
                .map_db()?;

            if let Some((mut rec, temp_was_plaintext)) = existing {
                let needs_temp_refresh = rec.code_mode == "temporary"
                    && (rec.temp_code.is_none()
                        || rec.code_hash.is_empty()
                        || rec.expires_at_ms.is_some_and(|e| now_ms > e));
                if needs_temp_refresh {
                    let fresh = generate_temp_assist_code();
                    let salt = random_hex(16);
                    let fresh_hash = hash_assist_code(&salt, &fresh);
                    let enc_temp = encrypt_assist_temp_code(user_id, &fresh)?;
                    let exp = now_ms.saturating_add(ASSIST_TEMP_CODE_TTL_MS);
                    tx.execute(
                        r#"
                        UPDATE remote_assist_devices
                        SET code_hash = ?1,
                            code_salt = ?2,
                            temp_code = ?3,
                            expires_at_ms = ?4,
                            updated_at_ms = ?5
                        WHERE user_id = ?6 AND device_id = ?7
                        "#,
                        params![
                            &fresh_hash,
                            &salt,
                            &enc_temp,
                            exp,
                            now_ms,
                            user_id as i64,
                            dev
                        ],
                    )
                    .map_db()?;
                    rec.code_hash = fresh_hash;
                    rec.code_salt = Some(salt);
                    rec.temp_code = Some(fresh);
                    rec.expires_at_ms = Some(exp);
                    rec.updated_at_ms = now_ms;
                } else if temp_was_plaintext && rec.code_mode == "temporary" {
                    // Transparently migrate legacy plaintext temp_code row to encrypted storage.
                    if let Some(ref plain) = rec.temp_code {
                        if let Ok(enc_temp) = encrypt_assist_temp_code(user_id, plain) {
                            let _ = tx.execute(
                                "UPDATE remote_assist_devices SET temp_code = ?1 WHERE user_id = ?2 AND device_id = ?3",
                                params![&enc_temp, user_id as i64, dev],
                            );
                        }
                    }
                }
                return Ok(rec);
            }

            let mut chosen_id = String::new();
            for _ in 0..32 {
                let cand = generate_9_digit_assist_id();
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM remote_assist_devices WHERE assist_id = ?1)",
                        params![&cand],
                        |r| r.get(0),
                    )
                    .map_db()?;
                if !exists {
                    chosen_id = cand;
                    break;
                }
            }
            if chosen_id.is_empty() {
                return Err(TelegramError::Internal(
                    "Failed to allocate unique 9-digit assist_id".to_string(),
                ));
            }

            let fresh = generate_temp_assist_code();
            let salt = random_hex(16);
            let fresh_hash = hash_assist_code(&salt, &fresh);
            let enc_temp = encrypt_assist_temp_code(user_id, &fresh)?;
            let exp = now_ms.saturating_add(ASSIST_TEMP_CODE_TTL_MS);
            tx.execute(
                r#"
                INSERT INTO remote_assist_devices (
                    user_id, device_id, assist_id, allow_assist, code_mode, code_hash, code_salt,
                    temp_code, failed_attempts, locked_until_ms, expires_at_ms,
                    created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, 1, 'temporary', ?4, ?5, ?6, 0, NULL, ?7, ?8, ?8)
                "#,
                params![
                    user_id as i64,
                    dev,
                    &chosen_id,
                    &fresh_hash,
                    &salt,
                    &enc_temp,
                    exp,
                    now_ms
                ],
            )
            .map_db()?;

            Ok(RemoteAssistDeviceRecord {
                user_id,
                device_id: dev.to_string(),
                assist_id: chosen_id,
                allow_assist: true,
                code_mode: "temporary".to_string(),
                code_hash: fresh_hash,
                code_salt: Some(salt),
                temp_code: Some(fresh),
                failed_attempts: 0,
                locked_until_ms: None,
                expires_at_ms: Some(exp),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
        })
    }

    pub fn reset_assist_temp_code(
        &self,
        user_id: u64,
        device_id: &str,
        now_ms: i64,
    ) -> Result<RemoteAssistDeviceRecord> {
        let mut rec = self.get_or_init_assist_device(user_id, device_id, now_ms)?;
        let fresh = generate_temp_assist_code();
        let salt = random_hex(16);
        let fresh_hash = hash_assist_code(&salt, &fresh);
        let enc_temp = encrypt_assist_temp_code(user_id, &fresh)?;
        let exp = now_ms.saturating_add(ASSIST_TEMP_CODE_TTL_MS);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE remote_assist_devices
                SET code_mode = 'temporary',
                    code_hash = ?1,
                    code_salt = ?2,
                    temp_code = ?3,
                    failed_attempts = 0,
                    locked_until_ms = NULL,
                    expires_at_ms = ?4,
                    updated_at_ms = ?5
                WHERE user_id = ?6 AND device_id = ?7
                "#,
                params![
                    &fresh_hash,
                    &salt,
                    &enc_temp,
                    exp,
                    now_ms,
                    user_id as i64,
                    &rec.device_id
                ],
            )
            .map_db()?;
            Ok(())
        })?;
        rec.code_mode = "temporary".to_string();
        rec.code_hash = fresh_hash;
        rec.code_salt = Some(salt);
        rec.temp_code = Some(fresh);
        rec.failed_attempts = 0;
        rec.locked_until_ms = None;
        rec.expires_at_ms = Some(exp);
        rec.updated_at_ms = now_ms;
        Ok(rec)
    }

    pub fn set_assist_custom_code(
        &self,
        user_id: u64,
        device_id: &str,
        custom_code: &str,
        now_ms: i64,
    ) -> Result<RemoteAssistDeviceRecord> {
        let trimmed = custom_code.trim();
        if !is_valid_custom_assist_code(trimmed) {
            return Err(TelegramError::Validation(
                "Custom assist code must be 8-16 alphanumeric characters containing both letters and digits"
                    .to_string(),
            ));
        }
        let mut rec = self.get_or_init_assist_device(user_id, device_id, now_ms)?;
        let salt = random_hex(16);
        let code_hash = hash_assist_code(&salt, trimmed);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE remote_assist_devices
                SET code_mode = 'custom',
                    code_hash = ?1,
                    code_salt = ?2,
                    temp_code = NULL,
                    failed_attempts = 0,
                    locked_until_ms = NULL,
                    expires_at_ms = NULL,
                    updated_at_ms = ?3
                WHERE user_id = ?4 AND device_id = ?5
                "#,
                params![
                    &code_hash,
                    &salt,
                    now_ms,
                    user_id as i64,
                    &rec.device_id
                ],
            )
            .map_db()?;
            Ok(())
        })?;
        rec.code_mode = "custom".to_string();
        rec.code_hash = code_hash;
        rec.code_salt = Some(salt);
        rec.temp_code = None;
        rec.failed_attempts = 0;
        rec.locked_until_ms = None;
        rec.expires_at_ms = None;
        rec.updated_at_ms = now_ms;
        Ok(rec)
    }

    pub fn set_assist_allow(
        &self,
        user_id: u64,
        device_id: &str,
        allow_assist: bool,
        now_ms: i64,
    ) -> Result<RemoteAssistDeviceRecord> {
        let mut rec = self.get_or_init_assist_device(user_id, device_id, now_ms)?;
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE remote_assist_devices SET allow_assist = ?1, updated_at_ms = ?2 WHERE user_id = ?3 AND device_id = ?4",
                params![if allow_assist { 1i64 } else { 0i64 }, now_ms, user_id as i64, &rec.device_id],
            ).map_db()?;
            Ok(())
        })?;
        rec.allow_assist = allow_assist;
        rec.updated_at_ms = now_ms;
        Ok(rec)
    }

    pub fn verify_assist_start(
        &self,
        raw_assist_id: &str,
        raw_code: &str,
        now_ms: i64,
    ) -> Result<AssistVerifyOutcome> {
        let assist_id = normalize_assist_id(raw_assist_id);
        if assist_id.len() != 9 {
            return Ok(AssistVerifyOutcome::NotFound);
        }
        let code_trimmed = raw_code.trim();

        self.pool.with_transaction(|tx| {
            let select_sql = format!(
                "SELECT {SELECT_ASSIST_COLS} FROM remote_assist_devices WHERE assist_id = ?1 LIMIT 1"
            );
            let rec: Option<RemoteAssistDeviceRecord> = tx
                .query_row(&select_sql, params![&assist_id], map_assist_row)
                .optional()
                .map_db()?;

            let Some(mut rec) = rec else {
                return Ok(AssistVerifyOutcome::NotFound);
            };

            if !rec.allow_assist {
                return Ok(AssistVerifyOutcome::AssistDisabled);
            }

            if let Some(until) = rec.locked_until_ms {
                if now_ms < until {
                    return Ok(AssistVerifyOutcome::RateLimited {
                        locked_until_ms: until,
                    });
                }
                rec.failed_attempts = 0;
                rec.locked_until_ms = None;
            }

            if rec.code_mode == "temporary"
                && (rec.code_hash.is_empty() || rec.expires_at_ms.is_some_and(|e| now_ms > e))
            {
                return Ok(AssistVerifyOutcome::CodeExpired);
            }

            let code_ok = !code_trimmed.is_empty()
                && verify_assist_code_hash(
                    &rec.code_hash,
                    rec.code_salt.as_deref(),
                    code_trimmed,
                );
            if !code_ok {
                let next_fails = rec.failed_attempts.saturating_add(1);
                let next_lock = if next_fails >= ASSIST_MAX_FAILED_ATTEMPTS {
                    Some(now_ms.saturating_add(ASSIST_LOCKOUT_MS))
                } else {
                    None
                };
                tx.execute(
                    r#"
                    UPDATE remote_assist_devices
                    SET failed_attempts = ?1,
                        locked_until_ms = ?2,
                        updated_at_ms = ?3
                    WHERE user_id = ?4 AND device_id = ?5
                    "#,
                    params![
                        next_fails,
                        next_lock,
                        now_ms,
                        rec.user_id as i64,
                        &rec.device_id
                    ],
                )
                .map_db()?;
                let remaining = (ASSIST_MAX_FAILED_ATTEMPTS - next_fails).max(0) as u32;
                return Ok(AssistVerifyOutcome::InvalidCode {
                    remaining_attempts: remaining,
                    locked_until_ms: next_lock,
                });
            }

            if rec.code_mode == "temporary" {
                // Single-use temporary code consumption: atomically invalidate on successful match
                // so a temp code can NEVER be replayed.
                tx.execute(
                    r#"
                    UPDATE remote_assist_devices
                    SET failed_attempts = 0,
                        locked_until_ms = NULL,
                        code_hash = '',
                        code_salt = NULL,
                        temp_code = NULL,
                        expires_at_ms = 0,
                        updated_at_ms = ?1
                    WHERE user_id = ?2 AND device_id = ?3
                    "#,
                    params![now_ms, rec.user_id as i64, &rec.device_id],
                )
                .map_db()?;
                rec.code_hash.clear();
                rec.code_salt = None;
                rec.temp_code = None;
                rec.expires_at_ms = Some(0);
            } else {
                tx.execute(
                    r#"
                    UPDATE remote_assist_devices
                    SET failed_attempts = 0,
                        locked_until_ms = NULL,
                        updated_at_ms = ?1
                    WHERE user_id = ?2 AND device_id = ?3
                    "#,
                    params![now_ms, rec.user_id as i64, &rec.device_id],
                )
                .map_db()?;
            }
            rec.failed_attempts = 0;
            rec.locked_until_ms = None;
            Ok(AssistVerifyOutcome::Authorized(rec))
        })
    }

    pub fn insert_remote_session(&self, sess: &RemoteSessionRecord) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO remote_sessions (
                    session_id, owner_user_id, controller_user_id, controller_kind,
                    controller_name, controller_platform, controller_id, target_node_id,
                    target_device_id, mode, active_tool, relay_mode, rtt_ms, fps,
                    temp_relay_token_hash, started_at_ms, last_activity_ms,
                    ended_at_ms, end_reason, consent_status, permissions_json,
                    bitrate_kbps, packet_loss_pct, codec, token_expires_at_ms, family_id
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18, ?19, ?20, ?21,
                    ?22, ?23, ?24, ?25, ?26
                )
                ON CONFLICT(session_id) DO UPDATE SET
                    last_activity_ms = excluded.last_activity_ms,
                    active_tool = excluded.active_tool,
                    relay_mode = excluded.relay_mode,
                    rtt_ms = excluded.rtt_ms,
                    fps = excluded.fps,
                    bitrate_kbps = COALESCE(excluded.bitrate_kbps, remote_sessions.bitrate_kbps),
                    packet_loss_pct = COALESCE(excluded.packet_loss_pct, remote_sessions.packet_loss_pct),
                    codec = COALESCE(excluded.codec, remote_sessions.codec),
                    consent_status = excluded.consent_status,
                    permissions_json = excluded.permissions_json,
                    ended_at_ms = excluded.ended_at_ms,
                    end_reason = excluded.end_reason
                "#,
                params![
                    sess.session_id,
                    sess.owner_user_id as i64,
                    sess.controller_user_id.map(|u| u as i64),
                    sess.controller_kind,
                    sess.controller_name,
                    sess.controller_platform,
                    sess.controller_id,
                    sess.target_node_id,
                    sess.target_device_id,
                    sess.mode,
                    sess.active_tool,
                    sess.relay_mode,
                    sess.rtt_ms.map(|v| v as i64),
                    sess.fps.map(|v| v as i64),
                    sess.temp_relay_token_hash,
                    sess.started_at_ms,
                    sess.last_activity_ms,
                    sess.ended_at_ms,
                    sess.end_reason,
                    sess.consent_status,
                    sess.permissions_json,
                    sess.bitrate_kbps.map(|v| v as i64),
                    sess.packet_loss_pct.map(|v| v as f64),
                    sess.codec,
                    sess.token_expires_at_ms,
                    sess.family_id,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_remote_session(&self, session_id: &str) -> Result<Option<RemoteSessionRecord>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_SESSION_COLS} FROM remote_sessions WHERE session_id = ?1 LIMIT 1"
            );
            conn.query_row(&sql, params![session_id.trim()], map_remote_session_row)
                .optional()
                .map_db()
        })
    }

    pub fn respond_remote_assist_consent(
        &self,
        owner_user_id: u64,
        session_id: &str,
        accept: bool,
        permissions_json: &str,
        now_ms: i64,
    ) -> Result<Option<RemoteSessionRecord>> {
        let sid = session_id.trim();
        self.pool.with_transaction(|tx| {
            let sql = format!(
                "SELECT {SELECT_SESSION_COLS} FROM remote_sessions WHERE session_id = ?1 AND owner_user_id = ?2 AND ended_at_ms IS NULL LIMIT 1"
            );
            let Some(mut rec) = tx
                .query_row(&sql, params![sid, owner_user_id as i64], map_remote_session_row)
                .optional()
                .map_db()?
            else {
                return Ok(None);
            };

            if accept {
                tx.execute(
                    r#"
                    UPDATE remote_sessions
                    SET consent_status = 'approved',
                        permissions_json = ?1,
                        last_activity_ms = ?2
                    WHERE session_id = ?3 AND owner_user_id = ?4 AND ended_at_ms IS NULL
                    "#,
                    params![permissions_json, now_ms, sid, owner_user_id as i64],
                )
                .map_db()?;
                rec.consent_status = "approved".to_string();
                rec.permissions_json = permissions_json.to_string();
                rec.last_activity_ms = now_ms;
            } else {
                tx.execute(
                    r#"
                    UPDATE remote_sessions
                    SET consent_status = 'denied',
                        ended_at_ms = ?1,
                        end_reason = 'denied_by_host',
                        last_activity_ms = ?1
                    WHERE session_id = ?2 AND owner_user_id = ?3 AND ended_at_ms IS NULL
                    "#,
                    params![now_ms, sid, owner_user_id as i64],
                )
                .map_db()?;
                rec.consent_status = "denied".to_string();
                rec.ended_at_ms = Some(now_ms);
                rec.end_reason = Some("denied_by_host".to_string());
                rec.last_activity_ms = now_ms;
            }
            Ok(Some(rec))
        })
    }

    pub fn update_remote_session_telemetry(
        &self,
        session_id: &str,
        relay_mode: Option<&str>,
        rtt_ms: Option<u32>,
        fps: Option<u32>,
        bitrate_kbps: Option<u32>,
        packet_loss_pct: Option<f32>,
        codec: Option<&str>,
        now_ms: i64,
    ) -> Result<bool> {
        let relay = relay_mode.map(str::trim).filter(|s| !s.is_empty());
        let codec_val = codec.map(str::trim).filter(|s| !s.is_empty());
        self.pool.with_conn(|conn| {
            let changed = conn
                .execute(
                    r#"
                    UPDATE remote_sessions
                    SET relay_mode = COALESCE(?1, relay_mode),
                        rtt_ms = COALESCE(?2, rtt_ms),
                        fps = COALESCE(?3, fps),
                        bitrate_kbps = COALESCE(?4, bitrate_kbps),
                        packet_loss_pct = COALESCE(?5, packet_loss_pct),
                        codec = COALESCE(?6, codec),
                        last_activity_ms = ?7
                    WHERE session_id = ?8 AND ended_at_ms IS NULL
                    "#,
                    params![
                        relay,
                        rtt_ms.map(|v| v as i64),
                        fps.map(|v| v as i64),
                        bitrate_kbps.map(|v| v as i64),
                        packet_loss_pct.map(|v| v as f64),
                        codec_val,
                        now_ms,
                        session_id.trim(),
                    ],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn update_remote_session_activity(
        &self,
        session_id: &str,
        active_tool: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE remote_sessions SET last_activity_ms = ?1, active_tool = ?2 WHERE session_id = ?3 AND ended_at_ms IS NULL",
                params![now_ms, active_tool, session_id],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn end_remote_session(
        &self,
        owner_user_id: u64,
        session_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let changed = conn
                .execute(
                    r#"
                    UPDATE remote_sessions
                    SET ended_at_ms = ?1, end_reason = ?2
                    WHERE session_id = ?3 AND owner_user_id = ?4 AND ended_at_ms IS NULL
                    "#,
                    params![now_ms, reason, session_id.trim(), owner_user_id as i64],
                )
                .map_db()?;
            Ok(changed > 0)
        })
    }

    pub fn end_remote_sessions_by_family_id(
        &self,
        owner_user_id: u64,
        family_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<Vec<String>> {
        self.pool.with_transaction(|tx| {
            let mut stmt = tx
                .prepare(
                    "SELECT session_id FROM remote_sessions WHERE owner_user_id = ?1 AND family_id = ?2 AND ended_at_ms IS NULL",
                )
                .map_db()?;
            let ids: Vec<String> = stmt
                .query_map(params![owner_user_id as i64, family_id], |r| r.get(0))
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            tx.execute(
                "UPDATE remote_sessions SET ended_at_ms = ?1, end_reason = ?2 WHERE owner_user_id = ?3 AND family_id = ?4 AND ended_at_ms IS NULL",
                params![now_ms, reason, owner_user_id as i64, family_id],
            )
            .map_db()?;
            Ok(ids)
        })
    }

    pub fn end_all_remote_sessions(
        &self,
        owner_user_id: u64,
        reason: &str,
        now_ms: i64,
    ) -> Result<Vec<String>> {
        self.pool.with_transaction(|tx| {
            let mut stmt = tx
                .prepare(
                    "SELECT session_id FROM remote_sessions WHERE owner_user_id = ?1 AND ended_at_ms IS NULL",
                )
                .map_db()?;
            let ids: Vec<String> = stmt
                .query_map(params![owner_user_id as i64], |r| r.get(0))
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            tx.execute(
                "UPDATE remote_sessions SET ended_at_ms = ?1, end_reason = ?2 WHERE owner_user_id = ?3 AND ended_at_ms IS NULL",
                params![now_ms, reason, owner_user_id as i64],
            )
            .map_db()?;
            Ok(ids)
        })
    }

    /// Reaps idle remote sessions whose `last_activity_ms < idle_cutoff_ms` so stale rows
    /// never remain active forever across disconnects or crashes.
    pub fn reap_idle_remote_sessions(
        &self,
        idle_cutoff_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<(u64, String)>> {
        self.pool.with_transaction(|tx| {
            let mut stmt = tx
                .prepare(
                    "SELECT owner_user_id, session_id FROM remote_sessions WHERE ended_at_ms IS NULL AND last_activity_ms < ?1",
                )
                .map_db()?;
            let pairs: Vec<(u64, String)> = stmt
                .query_map(params![idle_cutoff_ms], |r| {
                    Ok((r.get::<_, i64>(0)?.max(0) as u64, r.get(1)?))
                })
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            drop(stmt);

            if !pairs.is_empty() {
                tx.execute(
                    "UPDATE remote_sessions SET ended_at_ms = ?1, end_reason = 'idle_timeout' WHERE ended_at_ms IS NULL AND last_activity_ms < ?2",
                    params![now_ms, idle_cutoff_ms],
                )
                .map_db()?;
            }
            Ok(pairs)
        })
    }

    pub fn list_active_remote_sessions(
        &self,
        owner_user_id: u64,
    ) -> Result<Vec<RemoteSessionRecord>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_SESSION_COLS} FROM remote_sessions WHERE owner_user_id = ?1 AND ended_at_ms IS NULL ORDER BY started_at_ms DESC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![owner_user_id as i64], map_remote_session_row)
                .map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn verify_assist_relay_token(
        &self,
        raw_token: &str,
        session_id: &str,
    ) -> Result<Option<RemoteSessionRecord>> {
        self.verify_assist_relay_token_at(raw_token, session_id, chrono::Utc::now().timestamp_millis())
    }

    pub fn verify_assist_relay_token_at(
        &self,
        raw_token: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<Option<RemoteSessionRecord>> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let candidate_hash = sha256_hex(trimmed);
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_SESSION_COLS} FROM remote_sessions WHERE session_id = ?1 AND ended_at_ms IS NULL LIMIT 1"
            );
            let row = conn
                .query_row(&sql, params![session_id.trim()], map_remote_session_row)
                .optional()
                .map_db()?;
            let Some(rec) = row else {
                return Ok(None);
            };
            let Some(ref stored_hash) = rec.temp_relay_token_hash else {
                return Ok(None);
            };
            if !ct_str_eq(&candidate_hash, stored_hash) {
                return Ok(None);
            }
            let expired = match rec.token_expires_at_ms {
                Some(exp) => now_ms > exp,
                None => now_ms.saturating_sub(rec.started_at_ms) > ASSIST_RELAY_TOKEN_DEFAULT_TTL_MS,
            };
            if expired {
                return Ok(None);
            }
            Ok(Some(rec))
        })
    }

    pub fn verify_assist_relay_token_only(
        &self,
        raw_token: &str,
        now_ms: i64,
    ) -> Result<Option<RemoteSessionRecord>> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let candidate_hash = sha256_hex(trimmed);
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_SESSION_COLS} FROM remote_sessions WHERE temp_relay_token_hash = ?1 AND ended_at_ms IS NULL LIMIT 1"
            );
            let row = conn
                .query_row(&sql, params![&candidate_hash], map_remote_session_row)
                .optional()
                .map_db()?;
            let Some(rec) = row else {
                return Ok(None);
            };
            let Some(ref stored_hash) = rec.temp_relay_token_hash else {
                return Ok(None);
            };
            if !ct_str_eq(&candidate_hash, stored_hash) {
                return Ok(None);
            }
            let expired = match rec.token_expires_at_ms {
                Some(exp) => now_ms > exp,
                None => now_ms.saturating_sub(rec.started_at_ms) > ASSIST_RELAY_TOKEN_DEFAULT_TTL_MS,
            };
            if expired {
                return Ok(None);
            }
            Ok(Some(rec))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_remote_assist_temp_code_encrypted_at_rest_and_migrates_legacy_plaintext() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let now_ms = chrono::Utc::now().timestamp_millis();

        // Newly generated temp_code is stored encrypted (enc_v1$...), never plaintext.
        let rec = db
            .get_or_init_assist_device(9010, "mac-enc-1", now_ms)
            .expect("init assist device");
        let plain = rec.temp_code.clone().expect("decrypted temp_code");
        assert!(!plain.is_empty());

        let raw_stored: String = db
            .pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT temp_code FROM remote_assist_devices WHERE user_id = ?1 AND device_id = ?2",
                    params![9010i64, "mac-enc-1"],
                    |r| r.get(0),
                )
                .map_db()
            })
            .expect("read raw column");
        assert!(
            raw_stored.starts_with(ASSIST_TEMP_CODE_ENC_PREFIX),
            "temp_code must be stored encrypted with enc_v1$ prefix, got: {raw_stored}"
        );
        assert!(
            !raw_stored.contains(&plain),
            "plaintext temp_code must not appear in stored SQLite column"
        );

        // Subsequent read decrypts back to the exact same plaintext code.
        let rec2 = db
            .get_or_init_assist_device(9010, "mac-enc-1", now_ms + 1000)
            .expect("re-read assist device");
        assert_eq!(rec2.temp_code.as_deref(), Some(plain.as_str()));

        // Reset also encrypts at rest.
        let rec3 = db
            .reset_assist_temp_code(9010, "mac-enc-1", now_ms + 2000)
            .expect("reset temp code");
        let plain3 = rec3.temp_code.clone().expect("reset temp code");
        assert_ne!(plain3, plain);
        let raw_after_reset: String = db
            .pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT temp_code FROM remote_assist_devices WHERE user_id = ?1 AND device_id = ?2",
                    params![9010i64, "mac-enc-1"],
                    |r| r.get(0),
                )
                .map_db()
            })
            .expect("read raw column after reset");
        assert!(raw_after_reset.starts_with(ASSIST_TEMP_CODE_ENC_PREFIX));
        assert!(!raw_after_reset.contains(&plain3));

        // Simulate a legacy plaintext row in SQLite: reading it succeeds AND migrates to enc_v1$.
        let legacy_code = "Legacy99";
        let legacy_hash = sha256_hex(legacy_code);
        db.pool
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE remote_assist_devices SET temp_code = ?1, code_hash = ?2, code_salt = NULL WHERE user_id = ?3 AND device_id = ?4",
                    params![legacy_code, &legacy_hash, 9010i64, "mac-enc-1"],
                )
                .map_db()?;
                Ok(())
            })
            .expect("seed legacy plaintext row");

        let migrated = db
            .get_or_init_assist_device(9010, "mac-enc-1", now_ms + 3000)
            .expect("read and migrate legacy row");
        assert_eq!(migrated.temp_code.as_deref(), Some(legacy_code));

        let raw_after_migrate: String = db
            .pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT temp_code FROM remote_assist_devices WHERE user_id = ?1 AND device_id = ?2",
                    params![9010i64, "mac-enc-1"],
                    |r| r.get(0),
                )
                .map_db()
            })
            .expect("read raw column after migration");
        assert!(
            raw_after_migrate.starts_with(ASSIST_TEMP_CODE_ENC_PREFIX),
            "legacy plaintext row must be migrated to enc_v1$ on read"
        );
        assert!(!raw_after_migrate.contains(legacy_code));
    }
}

