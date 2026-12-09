//! SQLite persistence (Migration v64) for MiniApp cryptographic domain ownership verification,
//! immutable moderation audit logs, ownership dispute freezes, publisher profile resolution,
//! and per-user private Personal Web Shortcuts (`user_personal_web_shortcuts`).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use fabushi_harness::apps::{
    APP_STATUS_PENDING_ADMIN_REVIEW, APP_STATUS_PUBLISHED, APP_STATUS_SUSPENDED,
    DomainChallengeMaterial, DomainVerificationProof, build_proof_instructions,
    sanitize_publisher_username,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    PersonalWebShortcutDto, UpsertPersonalWebShortcutRequest, normalize_miniapp_category,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    DomainChallengeDto, DomainChallengeProofInstructionsDto, DomainOwnershipDisputeResponse,
    ModerationAuditEntryDto, VerifiedDomainDto,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::db::ServerDatabase;
use crate::db::fapp_store::{FappStoreError, ms_to_rfc3339};

/// Maximum verification probe attempts allowed per challenge per hour.
pub const MAX_DOMAIN_VERIFY_ATTEMPTS_PER_HOUR: u32 = 10;
/// Maximum new domain challenges a user may create per hour.
pub const MAX_DOMAIN_CHALLENGES_PER_HOUR: u32 = 30;
/// Maximum personal web shortcuts a single user may store.
pub const MAX_PERSONAL_WEB_SHORTCUTS_PER_USER: usize = 256;

/// Additive SQLite migration v64 adding domain ownership verification challenges, verified domain
/// claims, immutable moderation audit logs, private personal web shortcuts, and review metadata
/// columns on `fapp_packages`.
pub const MIGRATION_V64_MINIAPP_DOMAIN_VERIFY_AND_MODERATION: &str = r#"
CREATE TABLE IF NOT EXISTS fapp_domain_challenges (
    challenge_id TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL,
    normalized_host TEXT NOT NULL,
    nonce TEXT NOT NULL,
    token TEXT NOT NULL DEFAULT '',
    token_sha256 TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    verified_method TEXT,
    proof_snapshot_json TEXT,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    expires_at_ms INTEGER NOT NULL,
    verified_at_ms INTEGER,
    reverify_due_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_domain_challenges_user_host
    ON fapp_domain_challenges(user_id, normalized_host, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fapp_domain_challenges_expires
    ON fapp_domain_challenges(expires_at_ms);

CREATE TABLE IF NOT EXISTS fapp_verified_domains (
    normalized_host TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    challenge_id TEXT NOT NULL,
    method TEXT NOT NULL,
    proof_snapshot_json TEXT NOT NULL,
    verified_at TEXT NOT NULL,
    reverify_due_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_verified_domains_owner
    ON fapp_verified_domains(owner_user_id, status);

CREATE TABLE IF NOT EXISTS fapp_moderation_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id TEXT NOT NULL,
    version TEXT,
    normalized_host TEXT,
    actor_user_id INTEGER NOT NULL,
    actor_role TEXT NOT NULL,
    action TEXT NOT NULL,
    from_status TEXT,
    to_status TEXT,
    reason_codes_json TEXT NOT NULL DEFAULT '[]',
    notes TEXT,
    details_json TEXT,
    created_at TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_fapp_mod_audit_app
    ON fapp_moderation_audit_log(app_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_fapp_mod_audit_host
    ON fapp_moderation_audit_log(normalized_host, id DESC);

CREATE TABLE IF NOT EXISTS user_personal_web_shortcuts (
    user_id INTEGER NOT NULL,
    shortcut_id TEXT NOT NULL,
    title TEXT NOT NULL,
    url TEXT NOT NULL,
    canonical_origin TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    icon_url TEXT,
    icon_emoji TEXT,
    category TEXT NOT NULL DEFAULT 'productivity',
    pinned INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, shortcut_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_user_personal_web_shortcuts_user
    ON user_personal_web_shortcuts(user_id, pinned DESC, updated_at_ms DESC);

ALTER TABLE fapp_packages ADD COLUMN domain_verified INTEGER NOT NULL DEFAULT 0;
ALTER TABLE fapp_packages ADD COLUMN verified_domain_host TEXT;
ALTER TABLE fapp_packages ADD COLUMN domain_verified_at TEXT;
ALTER TABLE fapp_packages ADD COLUMN domain_verification_method TEXT;
ALTER TABLE fapp_packages ADD COLUMN reverify_due_at TEXT;
ALTER TABLE fapp_packages ADD COLUMN review_notes TEXT;
ALTER TABLE fapp_packages ADD COLUMN review_reason_codes_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE fapp_packages ADD COLUMN reviewed_by_user_id INTEGER;
ALTER TABLE fapp_packages ADD COLUMN reviewed_at TEXT;
"#;

/// Persisted domain-ownership verification challenge row.
#[derive(Debug, Clone)]
pub struct DomainChallengeRow {
    pub challenge_id: String,
    pub user_id: i64,
    pub normalized_host: String,
    pub nonce: String,
    pub token: String,
    pub token_sha256: String,
    pub status: String,
    pub verified_method: Option<String>,
    pub proof_snapshot_json: Option<String>,
    pub attempt_count: u32,
    pub last_error: Option<String>,
    pub expires_at_ms: i64,
    pub verified_at_ms: Option<i64>,
    pub reverify_due_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl DomainChallengeRow {
    pub fn to_dto(&self) -> DomainChallengeDto {
        let instr = build_proof_instructions(&self.normalized_host, &self.token);
        DomainChallengeDto {
            challenge_id: self.challenge_id.clone(),
            normalized_host: self.normalized_host.clone(),
            token: self.token.clone(),
            status: self.status.clone(),
            method: self.verified_method.clone(),
            expires_at: ms_to_rfc3339(self.expires_at_ms),
            verified_at: self.verified_at_ms.map(ms_to_rfc3339),
            reverify_due_at: self.reverify_due_at_ms.map(ms_to_rfc3339),
            instructions: DomainChallengeProofInstructionsDto {
                well_known_txt_url: instr.well_known_txt_url,
                well_known_json_url: instr.well_known_json_url,
                dns_txt_host: instr.dns_txt_host,
                dns_txt_apex_host: instr.dns_txt_apex_host,
                html_meta_tag: instr.html_meta_tag,
            },
        }
    }
}

/// Persisted active/historical verified domain ownership claim row.
#[derive(Debug, Clone)]
pub struct VerifiedDomainRow {
    pub normalized_host: String,
    pub owner_user_id: i64,
    pub challenge_id: String,
    pub method: String,
    pub proof_snapshot_json: String,
    pub verified_at: String,
    pub reverify_due_at: String,
    pub status: String,
    pub updated_at: String,
}

impl VerifiedDomainRow {
    pub fn verified_at_ms(&self) -> Option<i64> {
        DateTime::parse_from_rfc3339(&self.verified_at)
            .ok()
            .map(|dt| dt.timestamp_millis())
    }

    pub fn reverify_due_at_ms(&self) -> Option<i64> {
        DateTime::parse_from_rfc3339(&self.reverify_due_at)
            .ok()
            .map(|dt| dt.timestamp_millis())
    }

    pub fn is_active_at(&self, now_ms: i64) -> bool {
        if self.status != "active" {
            return false;
        }
        self.reverify_due_at_ms().is_none_or(|due| now_ms <= due)
    }

    pub fn to_dto(&self) -> VerifiedDomainDto {
        VerifiedDomainDto {
            normalized_host: self.normalized_host.clone(),
            owner_user_id: self.owner_user_id,
            challenge_id: self.challenge_id.clone(),
            method: self.method.clone(),
            status: self.status.clone(),
            verified_at: self.verified_at.clone(),
            reverify_due_at: self.reverify_due_at.clone(),
        }
    }
}

/// Append-only moderation & verification audit log payload.
pub struct NewModerationAuditEntry<'a> {
    pub app_id: &'a str,
    pub version: Option<&'a str>,
    pub normalized_host: Option<&'a str>,
    pub actor_user_id: i64,
    pub actor_role: &'a str,
    pub action: &'a str,
    pub from_status: Option<&'a str>,
    pub to_status: Option<&'a str>,
    pub reason_codes: &'a [String],
    pub notes: Option<&'a str>,
    pub details_json: Option<&'a str>,
    pub created_at: &'a str,
}

fn row_to_domain_challenge(row: &rusqlite::Row<'_>) -> rusqlite::Result<DomainChallengeRow> {
    Ok(DomainChallengeRow {
        challenge_id: row.get(0)?,
        user_id: row.get(1)?,
        normalized_host: row.get(2)?,
        nonce: row.get(3)?,
        token: row.get(4)?,
        token_sha256: row.get(5)?,
        status: row.get(6)?,
        verified_method: row.get(7)?,
        proof_snapshot_json: row.get(8)?,
        attempt_count: row.get::<_, i64>(9)?.max(0) as u32,
        last_error: row.get(10)?,
        expires_at_ms: row.get(11)?,
        verified_at_ms: row.get(12)?,
        reverify_due_at_ms: row.get(13)?,
        created_at_ms: row.get(14)?,
        updated_at_ms: row.get(15)?,
    })
}

fn row_to_verified_domain(row: &rusqlite::Row<'_>) -> rusqlite::Result<VerifiedDomainRow> {
    Ok(VerifiedDomainRow {
        normalized_host: row.get(0)?,
        owner_user_id: row.get(1)?,
        challenge_id: row.get(2)?,
        method: row.get(3)?,
        proof_snapshot_json: row.get(4)?,
        verified_at: row.get(5)?,
        reverify_due_at: row.get(6)?,
        status: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn row_to_shortcut(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersonalWebShortcutDto> {
    Ok(PersonalWebShortcutDto {
        shortcut_id: row.get(0)?,
        title: row.get(1)?,
        url: row.get(2)?,
        canonical_origin: row.get(3)?,
        description: row.get(4)?,
        icon_url: row.get(5)?,
        icon_emoji: row.get(6)?,
        category: row.get(7)?,
        pinned: row.get::<_, i64>(8)? != 0,
        created_at_ms: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

pub(crate) fn insert_moderation_audit_on_conn(
    conn: &rusqlite::Connection,
    entry: &NewModerationAuditEntry<'_>,
) -> Result<String, FappStoreError> {
    let reason_codes_json =
        serde_json::to_string(entry.reason_codes).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        "INSERT INTO fapp_moderation_audit_log (
            app_id, version, normalized_host, actor_user_id, actor_role, action,
            from_status, to_status, reason_codes_json, notes, details_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            entry.app_id,
            entry.version,
            entry.normalized_host,
            entry.actor_user_id,
            entry.actor_role,
            entry.action,
            entry.from_status,
            entry.to_status,
            reason_codes_json,
            entry.notes,
            entry.details_json,
            entry.created_at,
        ],
    )?;
    let row_id = conn.last_insert_rowid();
    Ok(format!("mod_{row_id}"))
}

impl ServerDatabase {
    /// Counts how many domain verification challenges `user_id` created since `since_ms`.
    pub fn count_recent_domain_challenges(
        &self,
        user_id: i64,
        since_ms: i64,
    ) -> Result<u32, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let cnt: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM fapp_domain_challenges
                         WHERE user_id = ?1 AND created_at_ms >= ?2",
                        params![user_id, since_ms],
                        |r| r.get(0),
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(cnt.max(0) as u32)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Inserts a newly issued domain verification challenge into `fapp_domain_challenges`.
    pub fn insert_domain_challenge(
        &self,
        material: &DomainChallengeMaterial,
    ) -> Result<DomainChallengeRow, FappStoreError> {
        let now_rfc3339 = ms_to_rfc3339(material.issued_at_ms);
        let mut outcome: Result<DomainChallengeRow, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if let Err(e) = tx.execute(
                "INSERT INTO fapp_domain_challenges (
                    challenge_id, user_id, normalized_host, nonce, token, token_sha256,
                    status, attempt_count, expires_at_ms, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 0, ?7, ?8, ?8)",
                params![
                    &material.challenge_id,
                    material.user_id,
                    &material.normalized_host,
                    &material.nonce,
                    &material.token,
                    &material.token_sha256_hex,
                    material.expires_at_ms,
                    material.issued_at_ms,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            let details = serde_json::json!({
                "challengeId": material.challenge_id,
                "expiresAtMs": material.expires_at_ms,
            })
            .to_string();
            let _ = insert_moderation_audit_on_conn(
                &tx,
                &NewModerationAuditEntry {
                    app_id: &format!("domain:{}", material.normalized_host),
                    version: None,
                    normalized_host: Some(&material.normalized_host),
                    actor_user_id: material.user_id,
                    actor_role: "publisher",
                    action: "domain_challenge_created",
                    from_status: None,
                    to_status: Some("pending"),
                    reason_codes: &[],
                    notes: None,
                    details_json: Some(&details),
                    created_at: &now_rfc3339,
                },
            );
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(DomainChallengeRow {
                challenge_id: material.challenge_id.clone(),
                user_id: material.user_id,
                normalized_host: material.normalized_host.clone(),
                nonce: material.nonce.clone(),
                token: material.token.clone(),
                token_sha256: material.token_sha256_hex.clone(),
                status: "pending".to_string(),
                verified_method: None,
                proof_snapshot_json: None,
                attempt_count: 0,
                last_error: None,
                expires_at_ms: material.expires_at_ms,
                verified_at_ms: None,
                reverify_due_at_ms: None,
                created_at_ms: material.issued_at_ms,
                updated_at_ms: material.issued_at_ms,
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Fetches a domain verification challenge by `challenge_id`.
    pub fn get_domain_challenge(
        &self,
        challenge_id: &str,
    ) -> Result<Option<DomainChallengeRow>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT challenge_id, user_id, normalized_host, nonce, token, token_sha256,
                            status, verified_method, proof_snapshot_json, attempt_count,
                            last_error, expires_at_ms, verified_at_ms, reverify_due_at_ms,
                            created_at_ms, updated_at_ms
                     FROM fapp_domain_challenges WHERE challenge_id = ?1",
                    params![challenge_id],
                    row_to_domain_challenge,
                )
                .optional()
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Atomically increments a challenge's verification probe attempt counter and records optional error.
    pub fn record_domain_challenge_attempt(
        &self,
        challenge_id: &str,
        last_error: Option<&str>,
        now_ms: i64,
    ) -> Result<u32, FappStoreError> {
        let mut out: Result<u32, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    out = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let affected = match tx.execute(
                "UPDATE fapp_domain_challenges
                 SET attempt_count = attempt_count + 1,
                     last_error = COALESCE(?2, last_error),
                     updated_at_ms = ?3
                 WHERE challenge_id = ?1",
                params![challenge_id, last_error, now_ms],
            ) {
                Ok(n) => n,
                Err(e) => {
                    out = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if affected == 0 {
                out = Err(FappStoreError::NotFound(format!(
                    "domain challenge `{challenge_id}` not found"
                )));
                return Ok(());
            }
            let cnt: i64 = match tx.query_row(
                "SELECT attempt_count FROM fapp_domain_challenges WHERE challenge_id = ?1",
                params![challenge_id],
                |r| r.get(0),
            ) {
                Ok(v) => v,
                Err(e) => {
                    out = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if let Err(e) = tx.commit() {
                out = Err(FappStoreError::from(e));
                return Ok(());
            }
            out = Ok(cnt.max(0) as u32);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        out
    }

    /// Updates `last_error` and `updated_at_ms` on a domain challenge without incrementing
    /// `attempt_count` again after a probe failure.
    pub fn update_domain_challenge_last_error(
        &self,
        challenge_id: &str,
        last_error: &str,
        now_ms: i64,
    ) -> Result<(), FappStoreError> {
        self.pool
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE fapp_domain_challenges
                     SET last_error = ?2,
                         updated_at_ms = ?3
                     WHERE challenge_id = ?1",
                    params![challenge_id, last_error, now_ms],
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(())
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Marks `challenge_id` verified, persists the immutable proof snapshot, upserts
    /// `fapp_verified_domains`, and appends an audit event.
    pub fn complete_domain_challenge_and_verify_domain(
        &self,
        challenge_id: &str,
        owner_user_id: i64,
        proof: &DomainVerificationProof,
    ) -> Result<VerifiedDomainRow, FappStoreError> {
        let verified_at = ms_to_rfc3339(proof.verified_at_ms);
        let reverify_due_at = ms_to_rfc3339(proof.reverify_due_at_ms);
        let proof_json = serde_json::to_string(proof)
            .map_err(|e| FappStoreError::Database(format!("serialize proof: {e}")))?;
        let method_str = proof.method.as_str();

        let mut outcome: Result<VerifiedDomainRow, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if let Err(e) = tx.execute(
                "UPDATE fapp_domain_challenges
                 SET status = 'verified',
                     verified_method = ?2,
                     proof_snapshot_json = ?3,
                     last_error = NULL,
                     verified_at_ms = ?4,
                     reverify_due_at_ms = ?5,
                     updated_at_ms = ?4
                 WHERE challenge_id = ?1",
                params![
                    challenge_id,
                    method_str,
                    &proof_json,
                    proof.verified_at_ms,
                    proof.reverify_due_at_ms,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            if let Err(e) = tx.execute(
                "INSERT INTO fapp_verified_domains (
                    normalized_host, owner_user_id, challenge_id, method,
                    proof_snapshot_json, verified_at, reverify_due_at, status, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?6)
                 ON CONFLICT(normalized_host) DO UPDATE SET
                    owner_user_id = excluded.owner_user_id,
                    challenge_id = excluded.challenge_id,
                    method = excluded.method,
                    proof_snapshot_json = excluded.proof_snapshot_json,
                    verified_at = excluded.verified_at,
                    reverify_due_at = excluded.reverify_due_at,
                    status = 'active',
                    updated_at = excluded.updated_at",
                params![
                    &proof.normalized_host,
                    owner_user_id,
                    challenge_id,
                    method_str,
                    &proof_json,
                    &verified_at,
                    &reverify_due_at,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            let _ = insert_moderation_audit_on_conn(
                &tx,
                &NewModerationAuditEntry {
                    app_id: &format!("domain:{}", proof.normalized_host),
                    version: None,
                    normalized_host: Some(&proof.normalized_host),
                    actor_user_id: owner_user_id,
                    actor_role: "publisher",
                    action: "domain_verified",
                    from_status: Some("pending"),
                    to_status: Some("verified"),
                    reason_codes: &[],
                    notes: Some(&format!("Verified via {method_str}")),
                    details_json: Some(&proof_json),
                    created_at: &verified_at,
                },
            );
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(VerifiedDomainRow {
                normalized_host: proof.normalized_host.clone(),
                owner_user_id,
                challenge_id: challenge_id.to_string(),
                method: method_str.to_string(),
                proof_snapshot_json: proof_json.clone(),
                verified_at: verified_at.clone(),
                reverify_due_at: reverify_due_at.clone(),
                status: "active".to_string(),
                updated_at: verified_at.clone(),
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Looks up the verified domain claim for `normalized_host` (case-insensitive).
    pub fn get_verified_domain_by_host(
        &self,
        normalized_host: &str,
    ) -> Result<Option<VerifiedDomainRow>, FappStoreError> {
        let clean = normalized_host.trim().to_ascii_lowercase();
        if clean.is_empty() {
            return Ok(None);
        }
        self.pool
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT normalized_host, owner_user_id, challenge_id, method,
                            proof_snapshot_json, verified_at, reverify_due_at, status, updated_at
                     FROM fapp_verified_domains
                     WHERE LOWER(normalized_host) = LOWER(?1)",
                    params![clean],
                    row_to_verified_domain,
                )
                .optional()
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Returns the active verified domain row if owned by `user_id` (even if expired, callers can inspect `reverify_due_at_ms`).
    pub fn get_verified_domain_for_user(
        &self,
        user_id: i64,
        normalized_host: &str,
    ) -> Result<Option<VerifiedDomainRow>, FappStoreError> {
        let Some(row) = self.get_verified_domain_by_host(normalized_host)? else {
            return Ok(None);
        };
        if row.owner_user_id == user_id && row.status == "active" {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Returns `true` iff `user_id` currently owns an active, unexpired verified domain for `normalized_host`.
    pub fn has_active_verified_domain_for_user(
        &self,
        user_id: i64,
        normalized_host: &str,
        now_ms: i64,
    ) -> bool {
        self.get_verified_domain_for_user(user_id, normalized_host)
            .ok()
            .flatten()
            .is_some_and(|row| row.is_active_at(now_ms))
    }

    /// Lists all verified domains owned by `user_id`.
    pub fn list_verified_domains_by_owner(
        &self,
        user_id: i64,
    ) -> Result<Vec<VerifiedDomainDto>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT normalized_host, owner_user_id, challenge_id, method,
                                proof_snapshot_json, verified_at, reverify_due_at, status, updated_at
                         FROM fapp_verified_domains
                         WHERE owner_user_id = ?1
                         ORDER BY verified_at DESC, normalized_host ASC",
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                let rows = stmt
                    .query_map(params![user_id], row_to_verified_domain)
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(rows.into_iter().map(|r| r.to_dto()).collect())
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Appends an immutable entry to `fapp_moderation_audit_log`.
    pub fn insert_moderation_audit(
        &self,
        entry: &NewModerationAuditEntry<'_>,
    ) -> Result<String, FappStoreError> {
        let mut out: Result<String, FappStoreError> =
            Err(FappStoreError::Database("audit insert did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            out = insert_moderation_audit_on_conn(conn, entry);
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        out
    }

    /// Lists immutable moderation & verification audit entries for `app_id` (newest first).
    pub fn list_moderation_audit_log(
        &self,
        app_id: &str,
    ) -> Result<Vec<ModerationAuditEntryDto>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, app_id, version, actor_user_id, actor_role, action,
                                from_status, to_status, reason_codes_json, notes,
                                details_json, created_at
                         FROM fapp_moderation_audit_log
                         WHERE app_id = ?1
                         ORDER BY id DESC
                         LIMIT 200",
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                let rows = stmt
                    .query_map(params![app_id], |r| {
                        let id: i64 = r.get(0)?;
                        let codes_raw: String = r.get(8)?;
                        let reason_codes: Vec<String> =
                            serde_json::from_str(&codes_raw).unwrap_or_default();
                        Ok(ModerationAuditEntryDto {
                            audit_id: format!("mod_{id}"),
                            app_id: r.get(1)?,
                            version: r.get(2)?,
                            actor_user_id: r.get(3)?,
                            actor_role: r.get(4)?,
                            action: r.get(5)?,
                            from_status: r.get(6)?,
                            to_status: r.get(7)?,
                            reason_codes,
                            notes: r.get(9)?,
                            details_json: r.get(10)?,
                            created_at: r.get(11)?,
                        })
                    })
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(rows)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Resolves `(sanitized_username, display_name)` from `users` for a batch of publisher user IDs.
    /// Never returns malformed `"."` or `""` usernames.
    pub fn lookup_publisher_profiles(
        &self,
        user_ids: &[i64],
    ) -> HashMap<i64, (Option<String>, Option<String>)> {
        let mut map = HashMap::new();
        let unique: Vec<i64> = user_ids.iter().copied().filter(|&id| id > 0).collect();
        if unique.is_empty() {
            return map;
        }
        let _ = self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare("SELECT username, first_name, last_name FROM users WHERE user_id = ?1")
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            for uid in unique {
                if let Ok(Some((un_opt, first_opt, last_opt))) = stmt
                    .query_row(params![uid], |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })
                    .optional()
                {
                    let clean_un = sanitize_publisher_username(un_opt.as_deref());
                    let first = first_opt.unwrap_or_default();
                    let last = last_opt.unwrap_or_default();
                    let full = format!("{} {}", first.trim(), last.trim()).trim().to_string();
                    let display = if !full.is_empty() {
                        Some(full)
                    } else {
                        clean_un.clone()
                    };
                    map.insert(uid, (clean_un, display));
                }
            }
            Ok(())
        });
        map
    }

    /// Freezes (`suspended`) an existing `hostedUrl` listing for `normalized_host` owned by another
    /// publisher once the real domain owner proves ownership via an active verified `challenge_id`.
    pub fn suspend_disputed_host_listing(
        &self,
        claimant_user_id: i64,
        challenge_id: &str,
        reason: &str,
        detail: Option<&str>,
        explicit_app_id: Option<&str>,
    ) -> Result<DomainOwnershipDisputeResponse, FappStoreError> {
        let reason_trimmed = reason.trim();
        if reason_trimmed.is_empty() || reason_trimmed.len() > 256 {
            return Err(FappStoreError::InvalidArgument(
                "dispute reason must be 1..=256 characters".to_string(),
            ));
        }
        let challenge = self
            .get_domain_challenge(challenge_id)?
            .ok_or_else(|| {
                FappStoreError::NotFound(format!("domain challenge `{challenge_id}` not found"))
            })?;
        if challenge.user_id != claimant_user_id || challenge.status != "verified" {
            return Err(FappStoreError::Forbidden(
                "ownership dispute requires a verified domain challenge owned by your account"
                    .to_string(),
            ));
        }
        let host = challenge.normalized_host.clone();
        let now_ms = Utc::now().timestamp_millis();
        if !self.has_active_verified_domain_for_user(claimant_user_id, &host, now_ms) {
            return Err(FappStoreError::Forbidden(format!(
                "your account does not hold an active verified domain claim for `{host}`"
            )));
        }

        let target_origin = format!("https://{host}");
        let now_rfc3339 = Utc::now().to_rfc3339();
        let dispute_id = format!("disp_{}", Uuid::new_v4().simple());
        let note_text = match detail.map(str::trim).filter(|s| !s.is_empty()) {
            Some(d) => format!("Domain ownership dispute ({reason_trimmed}): {d}"),
            None => format!("Domain ownership dispute: {reason_trimmed}"),
        };

        let mut outcome: Result<DomainOwnershipDisputeResponse, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };

            let target: Option<(String, String, i64, String)> = if let Some(app_id) = explicit_app_id
            {
                match tx
                    .query_row(
                        "SELECT app_id, version, publisher_user_id, status FROM fapp_packages
                         WHERE app_id = ?1
                           AND distribution_kind = 'hostedUrl'
                           AND LOWER(canonical_origin) = LOWER(?2)
                         ORDER BY published_at_ms DESC, id DESC LIMIT 1",
                        params![app_id, &target_origin],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                }
            } else {
                match tx
                    .query_row(
                        "SELECT app_id, version, publisher_user_id, status FROM fapp_packages
                         WHERE distribution_kind = 'hostedUrl'
                           AND LOWER(canonical_origin) = LOWER(?1)
                           AND status IN (?2, ?3)
                         ORDER BY published_at_ms DESC, id DESC LIMIT 1",
                        params![
                            &target_origin,
                            APP_STATUS_PUBLISHED,
                            APP_STATUS_PENDING_ADMIN_REVIEW
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                }
            };

            let Some((app_id, version, existing_owner, prev_status)) = target else {
                outcome = Err(FappStoreError::NotFound(format!(
                    "no active hosted listing found for `{host}`"
                )));
                return Ok(());
            };
            if existing_owner == claimant_user_id {
                outcome = Err(FappStoreError::Conflict(format!(
                    "app `{app_id}` is already owned by your account; use unpublish instead"
                )));
                return Ok(());
            }

            let reason_codes = vec!["owner_dispute".to_string()];
            let reason_codes_json = serde_json::to_string(&reason_codes).unwrap_or_else(|_| "[]".into());
            if let Err(e) = tx.execute(
                "UPDATE fapp_packages
                 SET status = ?1,
                     review_notes = ?2,
                     review_reason_codes_json = ?3,
                     updated_at = ?4
                 WHERE app_id = ?5",
                params![
                    APP_STATUS_SUSPENDED,
                    &note_text,
                    &reason_codes_json,
                    &now_rfc3339,
                    &app_id
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }

            let details = serde_json::json!({
                "disputeId": dispute_id,
                "challengeId": challenge_id,
                "previousOwnerUserId": existing_owner,
                "claimantUserId": claimant_user_id,
                "normalizedHost": host,
            })
            .to_string();
            let _ = insert_moderation_audit_on_conn(
                &tx,
                &NewModerationAuditEntry {
                    app_id: &app_id,
                    version: Some(&version),
                    normalized_host: Some(&host),
                    actor_user_id: claimant_user_id,
                    actor_role: "verified_domain_owner",
                    action: "ownership_dispute_freeze",
                    from_status: Some(&prev_status),
                    to_status: Some(APP_STATUS_SUSPENDED),
                    reason_codes: &reason_codes,
                    notes: Some(&note_text),
                    details_json: Some(&details),
                    created_at: &now_rfc3339,
                },
            );
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(DomainOwnershipDisputeResponse {
                dispute_id: dispute_id.clone(),
                app_id,
                normalized_host: host.clone(),
                app_status: APP_STATUS_SUSPENDED.to_string(),
                frozen: true,
                message: format!(
                    "Verified domain ownership confirmed for `{host}`; disputed listing immediately suspended pending administrator arbitration"
                ),
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Lists all private personal web shortcuts saved by `user_id`.
    pub fn list_personal_web_shortcuts(
        &self,
        user_id: i64,
    ) -> Result<Vec<PersonalWebShortcutDto>, FappStoreError> {
        self.pool
            .with_reader(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT shortcut_id, title, url, canonical_origin, description,
                                icon_url, icon_emoji, category, pinned, created_at_ms, updated_at_ms
                         FROM user_personal_web_shortcuts
                         WHERE user_id = ?1
                         ORDER BY pinned DESC, updated_at_ms DESC, shortcut_id ASC",
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                let rows = stmt
                    .query_map(params![user_id], row_to_shortcut)
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                Ok(rows)
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))
    }

    /// Creates or updates a private per-user personal web shortcut (never enters public catalog).
    pub fn upsert_personal_web_shortcut(
        &self,
        user_id: i64,
        shortcut_id: &str,
        req: &UpsertPersonalWebShortcutRequest,
        canonical_origin: &str,
        now_ms: i64,
    ) -> Result<PersonalWebShortcutDto, FappStoreError> {
        let clean_id = shortcut_id.trim();
        if clean_id.is_empty()
            || clean_id.len() > 128
            || !clean_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(FappStoreError::InvalidArgument(
                "shortcut_id must be 1..=128 ASCII [A-Za-z0-9._-] characters".to_string(),
            ));
        }
        let title = req.title.trim();
        if title.is_empty() || title.chars().count() > 120 {
            return Err(FappStoreError::InvalidArgument(
                "shortcut title must be 1..=120 characters".to_string(),
            ));
        }
        let description = req
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .chars()
            .take(500)
            .collect::<String>();
        let category = normalize_miniapp_category(req.category.as_deref().unwrap_or("productivity"));
        let icon_url = req
            .icon_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let icon_emoji = req
            .icon_emoji
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let pinned = req.pinned.unwrap_or(false);

        let mut outcome: Result<PersonalWebShortcutDto, FappStoreError> =
            Err(FappStoreError::Database("transaction did not run".into()));
        let db_res = self.pool.with_conn(|conn| {
            let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            let existing_created: Option<i64> = match tx
                .query_row(
                    "SELECT created_at_ms FROM user_personal_web_shortcuts
                     WHERE user_id = ?1 AND shortcut_id = ?2",
                    params![user_id, clean_id],
                    |r| r.get(0),
                )
                .optional()
            {
                Ok(v) => v,
                Err(e) => {
                    outcome = Err(FappStoreError::from(e));
                    return Ok(());
                }
            };
            if existing_created.is_none() {
                let total: i64 = match tx.query_row(
                    "SELECT COUNT(*) FROM user_personal_web_shortcuts WHERE user_id = ?1",
                    params![user_id],
                    |r| r.get(0),
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        outcome = Err(FappStoreError::from(e));
                        return Ok(());
                    }
                };
                if total as usize >= MAX_PERSONAL_WEB_SHORTCUTS_PER_USER {
                    outcome = Err(FappStoreError::QuotaExceeded(format!(
                        "maximum {MAX_PERSONAL_WEB_SHORTCUTS_PER_USER} personal web shortcuts reached"
                    )));
                    return Ok(());
                }
            }
            let created_at_ms = existing_created.unwrap_or(now_ms);
            if let Err(e) = tx.execute(
                "INSERT INTO user_personal_web_shortcuts (
                    user_id, shortcut_id, title, url, canonical_origin, description,
                    icon_url, icon_emoji, category, pinned, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(user_id, shortcut_id) DO UPDATE SET
                    title = excluded.title,
                    url = excluded.url,
                    canonical_origin = excluded.canonical_origin,
                    description = excluded.description,
                    icon_url = excluded.icon_url,
                    icon_emoji = excluded.icon_emoji,
                    category = excluded.category,
                    pinned = excluded.pinned,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    user_id,
                    clean_id,
                    title,
                    req.url.trim(),
                    canonical_origin,
                    &description,
                    icon_url.as_deref(),
                    icon_emoji.as_deref(),
                    &category,
                    i64::from(pinned),
                    created_at_ms,
                    now_ms,
                ],
            ) {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            if let Err(e) = tx.commit() {
                outcome = Err(FappStoreError::from(e));
                return Ok(());
            }
            outcome = Ok(PersonalWebShortcutDto {
                shortcut_id: clean_id.to_string(),
                title: title.to_string(),
                url: req.url.trim().to_string(),
                canonical_origin: canonical_origin.to_string(),
                icon_url: icon_url.clone(),
                icon_emoji: icon_emoji.clone(),
                category: category.clone(),
                description: description.clone(),
                pinned,
                created_at_ms,
                updated_at_ms: now_ms,
            });
            Ok(())
        });
        if let Err(e) = db_res {
            return Err(FappStoreError::Database(e.to_string()));
        }
        outcome
    }

    /// Deletes a private per-user personal web shortcut.
    pub fn delete_personal_web_shortcut(
        &self,
        user_id: i64,
        shortcut_id: &str,
    ) -> Result<bool, FappStoreError> {
        let mut deleted = false;
        self.pool
            .with_conn(|conn| {
                let n = conn
                    .execute(
                        "DELETE FROM user_personal_web_shortcuts WHERE user_id = ?1 AND shortcut_id = ?2",
                        params![user_id, shortcut_id.trim()],
                    )
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
                deleted = n > 0;
                Ok(())
            })
            .map_err(|e| FappStoreError::Database(e.to_string()))?;
        Ok(deleted)
    }
}
