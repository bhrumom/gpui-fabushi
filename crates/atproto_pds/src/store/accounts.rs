//! Account, session, app password, invite code, preference, moderation report, and bot-link storage.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use atproto_core::lexicon::app_bsky::actor::Preferences;
use atproto_core::lexicon::com_atproto::moderation::{CreateReportOutput, ModerationReasonType, ReportSubject};
use atproto_core::lexicon::com_atproto::server::{AccountStatus, InviteCode, InviteCodeUse};
use atproto_core::syntax::{Datetime, Did, DidDocument, Handle};

use crate::error::{PdsError, PdsResult};
use crate::store::PdsStore;

/// Persisted PDS account record.
#[derive(Clone, Debug)]
pub struct AccountRow {
    pub did: Did,
    pub handle: Handle,
    pub email: Option<String>,
    pub email_confirmed: bool,
    pub password_hash: String,
    pub signing_key_enc: Vec<u8>,
    pub signing_key_multikey: String,
    pub did_doc_json: String,
    pub active: bool,
    pub status: Option<AccountStatus>,
    pub invite_code: Option<String>,
    pub invites_disabled: bool,
    pub created_at: Datetime,
    pub deactivated_at: Option<Datetime>,
}

impl AccountRow {
    /// Parses the persisted JSON DID Document.
    pub fn did_document(&self) -> PdsResult<DidDocument> {
        Ok(serde_json::from_str(&self.did_doc_json)?)
    }

    /// Parses the persisted DID Document as a generic JSON value.
    pub fn did_doc_value(&self) -> PdsResult<serde_json::Value> {
        Ok(serde_json::from_str(&self.did_doc_json)?)
    }
}

/// Persisted session metadata row.
#[derive(Clone, Debug)]
pub struct SessionRow {
    pub jti: String,
    pub did: Did,
    pub app_password_name: Option<String>,
    pub scope: String,
    pub revoked: bool,
    pub expires_at: i64,
}

/// Persisted app password record.
#[derive(Clone, Debug)]
pub struct AppPasswordRow {
    pub name: String,
    pub password_hash: String,
    pub privileged: bool,
    pub created_at: Datetime,
}

/// Persisted bot-account link row.
#[derive(Clone, Debug)]
pub struct BotAccountLinkRow {
    pub bot_user_id: String,
    pub owner_did: Did,
    pub did: Did,
}

pub(crate) fn account_status_to_str(status: AccountStatus) -> &'static str {
    match status {
        AccountStatus::Takendown => "takendown",
        AccountStatus::Suspended => "suspended",
        AccountStatus::Deactivated => "deactivated",
        AccountStatus::Throttled => "throttled",
        AccountStatus::Deleted => "deleted",
    }
}

pub(crate) fn parse_account_status(raw: Option<String>) -> Option<AccountStatus> {
    match raw.as_deref() {
        Some("takendown") => Some(AccountStatus::Takendown),
        Some("suspended") => Some(AccountStatus::Suspended),
        Some("deactivated") => Some(AccountStatus::Deactivated),
        Some("throttled") => Some(AccountStatus::Throttled),
        Some("deleted") => Some(AccountStatus::Deleted),
        _ => None,
    }
}

fn map_account_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AccountRow> {
    let did_str: String = row.get(0)?;
    let handle_str: String = row.get(1)?;
    let email: Option<String> = row.get(2)?;
    let email_confirmed: i64 = row.get(3)?;
    let password_hash: String = row.get(4)?;
    let signing_key_enc: Vec<u8> = row.get(5)?;
    let signing_key_multikey: String = row.get(6)?;
    let did_doc_json: String = row.get(7)?;
    let active: i64 = row.get(8)?;
    let status_str: Option<String> = row.get(9)?;
    let invite_code: Option<String> = row.get(10)?;
    let invites_disabled: i64 = row.get(11)?;
    let created_at_str: String = row.get(12)?;
    let deactivated_at_str: Option<String> = row.get(13)?;

    let did = Did::parse(&did_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let handle = Handle::parse(&handle_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = Datetime::parse(&created_at_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let deactivated_at = match deactivated_at_str {
        Some(s) => Some(Datetime::parse(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(13, rusqlite::types::Type::Text, Box::new(e))
        })?),
        None => None,
    };

    Ok(AccountRow {
        did,
        handle,
        email,
        email_confirmed: email_confirmed != 0,
        password_hash,
        signing_key_enc,
        signing_key_multikey,
        did_doc_json,
        active: active != 0,
        status: parse_account_status(status_str),
        invite_code,
        invites_disabled: invites_disabled != 0,
        created_at,
        deactivated_at,
    })
}

const ACCOUNT_SELECT_COLS: &str = "did, handle, email, email_confirmed, password_hash, \
    signing_key_enc, signing_key_multikey, did_doc_json, active, status, invite_code, \
    invites_disabled, created_at, deactivated_at";

impl PdsStore {
    /// Inserts a new account row inside the current database.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_account(
        &self,
        did: &Did,
        handle: &Handle,
        email: Option<&str>,
        password_hash: &str,
        signing_key_enc: &[u8],
        signing_key_multikey: &str,
        did_doc_json: &str,
        invite_code: Option<&str>,
        user_id: Option<&str>,
        created_at: &Datetime,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO accounts (
                did, handle, email, email_confirmed, password_hash, signing_key_enc,
                signing_key_multikey, did_doc_json, active, status, invite_code,
                invites_disabled, created_at, deactivated_at, user_id
            ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, 1, NULL, ?8, 0, ?9, NULL, ?10)",
            params![
                did.as_str(),
                handle.normalized_str(),
                email,
                password_hash,
                signing_key_enc,
                signing_key_multikey,
                did_doc_json,
                invite_code,
                created_at.as_str(),
                user_id,
            ],
        )
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("UNIQUE constraint failed: accounts.handle") {
                PdsError::HandleNotAvailable(format!(
                    "handle '{}' is already taken",
                    handle.normalized_str()
                ))
            } else if msg.contains("UNIQUE constraint failed: accounts.did") {
                PdsError::InvalidRequest(format!("account DID '{did}' already exists"))
            } else {
                PdsError::Database(msg)
            }
        })?;
        Ok(())
    }

    /// Looks up an account by DID.
    pub fn get_account_by_did(&self, did: &Did) -> PdsResult<Option<AccountRow>> {
        self.with_reader(|conn| {
            let sql = format!("SELECT {ACCOUNT_SELECT_COLS} FROM accounts WHERE did = ?1");
            let mut stmt = conn.prepare_cached(&sql)?;
            Ok(stmt.query_row(params![did.as_str()], map_account_row).optional()?)
        })
    }

    /// Looks up an account by handle (case-insensitive via `UNIQUE COLLATE NOCASE` B-tree index).
    pub fn get_account_by_handle(&self, handle: &str) -> PdsResult<Option<AccountRow>> {
        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACCOUNT_SELECT_COLS} FROM accounts WHERE handle = ?1 COLLATE NOCASE"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            Ok(stmt
                .query_row(params![handle.trim()], map_account_row)
                .optional()?)
        })
    }

    /// Looks up an account by handle, DID, or email identifier.
    pub fn get_account_by_identifier(&self, identifier: &str) -> PdsResult<Option<AccountRow>> {
        let ident = identifier.trim();
        self.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACCOUNT_SELECT_COLS} FROM accounts \
                 WHERE did = ?1 OR handle = ?1 COLLATE NOCASE OR LOWER(email) = LOWER(?1) LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            Ok(stmt.query_row(params![ident], map_account_row).optional()?)
        })
    }

    /// Looks up an account by external `user_id` mapping.
    pub fn get_account_by_user_id(&self, user_id: &str) -> PdsResult<Option<AccountRow>> {
        self.with_reader(|conn| {
            let sql = format!("SELECT {ACCOUNT_SELECT_COLS} FROM accounts WHERE user_id = ?1");
            let mut stmt = conn.prepare_cached(&sql)?;
            Ok(stmt.query_row(params![user_id], map_account_row).optional()?)
        })
    }
}

impl PdsStore {
    /// Updates an account's handle and DID document JSON.
    pub fn update_account_handle(
        &self,
        did: &Did,
        new_handle: &Handle,
        did_doc_json: &str,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "UPDATE accounts SET handle = ?1, did_doc_json = ?2 WHERE did = ?3",
            params![new_handle.normalized_str(), did_doc_json, did.as_str()],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE constraint failed: accounts.handle") {
                PdsError::HandleNotAvailable(format!(
                    "handle '{}' is already taken",
                    new_handle.normalized_str()
                ))
            } else {
                PdsError::Database(e.to_string())
            }
        })?;
        Ok(())
    }

    /// Updates an account's activation and status fields.
    pub fn set_account_status(
        &self,
        did: &Did,
        active: bool,
        status: Option<AccountStatus>,
        deactivated_at: Option<&Datetime>,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE accounts SET active = ?1, status = ?2, deactivated_at = ?3 WHERE did = ?4",
            params![
                if active { 1i64 } else { 0i64 },
                status.map(account_status_to_str),
                deactivated_at.map(Datetime::as_str),
                did.as_str(),
            ],
        )?;
        if updated == 0 {
            return Err(PdsError::RepoNotFound(format!("account '{did}' not found")));
        }
        Ok(())
    }

    /// Disables invite code usage/creation for an account.
    pub fn disable_account_invites(&self, did: &Did) -> PdsResult<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE accounts SET invites_disabled = 1 WHERE did = ?1",
            params![did.as_str()],
        )?;
        if updated == 0 {
            return Err(PdsError::RepoNotFound(format!("account '{did}' not found")));
        }
        conn.execute(
            "UPDATE invite_codes SET disabled = 1 WHERE for_account = ?1",
            params![did.as_str()],
        )?;
        Ok(())
    }

    /// Deletes an account and cascades deletion across sessions, repo data, and blobs atomically.
    pub fn delete_account(&self, did: &Did) -> PdsResult<bool> {
        let disk_paths: Vec<String> = {
            let conn = self.lock_conn();
            let mut stmt = conn.prepare_cached(
                "SELECT disk_path FROM blobs WHERE did = ?1 AND disk_path IS NOT NULL",
            )?;
            let rows = stmt
                .query_map(params![did.as_str()], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let deleted = {
            let conn = self.lock_conn();
            let tx = conn.unchecked_transaction()?;
            tx.execute("DELETE FROM sessions WHERE did = ?1", params![did.as_str()])?;
            tx.execute(
                "DELETE FROM app_passwords WHERE did = ?1",
                params![did.as_str()],
            )?;
            let count = tx.execute("DELETE FROM accounts WHERE did = ?1", params![did.as_str()])?;
            tx.commit()?;
            count
        };
        for path in disk_paths {
            if let Err(err) = std::fs::remove_file(&path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(
                    did = %did,
                    blob_path = %path,
                    error = %err,
                    "failed to remove blob file during account deletion"
                );
            }
        }
        Ok(deleted > 0)
    }

    /// Persists a new session JTI record.
    pub fn insert_session(
        &self,
        jti: &str,
        did: &Did,
        app_password_name: Option<&str>,
        scope: &str,
        expires_at: i64,
    ) -> PdsResult<()> {
        let now = Datetime::now();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO sessions (jti, did, app_password_name, scope, revoked, expires_at, created_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
            params![
                jti,
                did.as_str(),
                app_password_name,
                scope,
                expires_at,
                now.as_str()
            ],
        )?;
        Ok(())
    }

    /// Loads a session row by its JTI.
    pub fn get_session(&self, jti: &str) -> PdsResult<Option<SessionRow>> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT jti, did, app_password_name, scope, revoked, expires_at
                 FROM sessions WHERE jti = ?1",
                params![jti],
                |row| {
                    let did_str: String = row.get(1)?;
                    let did = Did::parse(&did_str).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(SessionRow {
                        jti: row.get(0)?,
                        did,
                        app_password_name: row.get(2)?,
                        scope: row.get(3)?,
                        revoked: row.get::<_, i64>(4)? != 0,
                        expires_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Atomically revokes a session JTI. Returns `true` if the session existed and was not previously revoked.
    pub fn revoke_session(&self, jti: &str) -> PdsResult<bool> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE sessions SET revoked = 1 WHERE jti = ?1 AND revoked = 0",
            params![jti],
        )?;
        Ok(changed > 0)
    }

    /// Inserts a new app password for `did`.
    pub fn insert_app_password(
        &self,
        did: &Did,
        name: &str,
        password_hash: &str,
        privileged: bool,
        created_at: &Datetime,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO app_passwords (did, name, password_hash, privileged, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                did.as_str(),
                name,
                password_hash,
                if privileged { 1i64 } else { 0i64 },
                created_at.as_str()
            ],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE constraint failed")
                || e.to_string().contains("PRIMARY KEY")
            {
                PdsError::InvalidRequest(format!("app password '{name}' already exists"))
            } else {
                PdsError::Database(e.to_string())
            }
        })?;
        Ok(())
    }

    /// Lists all app passwords belonging to `did`.
    pub fn list_app_passwords(&self, did: &Did) -> PdsResult<Vec<AppPasswordRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT name, password_hash, privileged, created_at
                 FROM app_passwords WHERE did = ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map(params![did.as_str()], |row| {
                    let created_str: String = row.get(3)?;
                    let created_at = Datetime::parse(&created_str).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(AppPasswordRow {
                        name: row.get(0)?,
                        password_hash: row.get(1)?,
                        privileged: row.get::<_, i64>(2)? != 0,
                        created_at,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Deletes an app password and revokes all sessions created with it.
    pub fn revoke_app_password(&self, did: &Did, name: &str) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "DELETE FROM app_passwords WHERE did = ?1 AND name = ?2",
            params![did.as_str(), name],
        )?;
        conn.execute(
            "UPDATE sessions SET revoked = 1 WHERE did = ?1 AND app_password_name = ?2",
            params![did.as_str(), name],
        )?;
        Ok(())
    }
}

impl PdsStore {
    /// Creates an invite code row.
    pub fn insert_invite_code(
        &self,
        code: &str,
        available: u64,
        for_account: &str,
        created_by: &str,
        created_at: &Datetime,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO invite_codes (code, available, disabled, for_account, created_by, created_at)
             VALUES (?1, ?2, 0, ?3, ?4, ?5)",
            params![code, available as i64, for_account, created_by, created_at.as_str()],
        )?;
        Ok(())
    }

    /// Validates an invite code is active and has remaining uses.
    pub fn validate_invite_code(&self, code: &str) -> PdsResult<()> {
        self.with_reader(|conn| {
            let row: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT available, disabled FROM invite_codes WHERE code = ?1",
                    params![code],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((available, disabled)) = row else {
                return Err(PdsError::InvalidInviteCode(format!(
                    "invite code '{code}' does not exist"
                )));
            };
            if disabled != 0 {
                return Err(PdsError::InvalidInviteCode(format!(
                    "invite code '{code}' is disabled"
                )));
            }
            let used: i64 = conn.query_row(
                "SELECT COUNT(*) FROM invite_code_uses WHERE code = ?1",
                params![code],
                |r| r.get(0),
            )?;
            if used >= available {
                return Err(PdsError::InvalidInviteCode(format!(
                    "invite code '{code}' has no remaining uses"
                )));
            }
            Ok(())
        })
    }

    /// Records usage of an invite code by `used_by`.
    pub fn record_invite_code_use(
        &self,
        code: &str,
        used_by: &Did,
        used_at: &Datetime,
    ) -> PdsResult<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO invite_code_uses (code, used_by, used_at) VALUES (?1, ?2, ?3)",
            params![code, used_by.as_str(), used_at.as_str()],
        )?;
        Ok(())
    }

    /// Loads an invite code with all its usage entries.
    pub fn get_invite_code(&self, code: &str) -> PdsResult<Option<InviteCode>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT code, available, disabled, for_account, created_by, created_at
                     FROM invite_codes WHERE code = ?1",
                    params![code],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()?;
            let Some((code_s, available, disabled, for_account, created_by, created_at_s)) = row
            else {
                return Ok(None);
            };
            let mut stmt = conn.prepare_cached(
                "SELECT used_by, used_at FROM invite_code_uses WHERE code = ?1 ORDER BY used_at ASC",
            )?;
            let raw_uses = stmt
                .query_map(params![&code_s], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut uses = Vec::with_capacity(raw_uses.len());
            for (by_s, at_s) in raw_uses {
                uses.push(InviteCodeUse {
                    used_by: Did::parse(&by_s)?,
                    used_at: Datetime::parse(&at_s)?,
                });
            }
            Ok(Some(InviteCode {
                code: code_s,
                available: available.max(0) as u64,
                disabled: disabled != 0,
                for_account,
                created_by,
                created_at: Datetime::parse(&created_at_s)?,
                uses,
            }))
        })
    }

    /// Lists all invite codes assigned to `for_account`.
    pub fn list_invite_codes_for_account(
        &self,
        did: &Did,
        include_used: bool,
    ) -> PdsResult<Vec<InviteCode>> {
        let codes: Vec<String> = self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT code FROM invite_codes WHERE for_account = ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt
                .query_map(params![did.as_str()], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        let mut out = Vec::new();
        for code in codes {
            if let Some(inv) = self.get_invite_code(&code)?
                && (include_used || (inv.uses.len() as u64) < inv.available)
            {
                out.push(inv);
            }
        }
        Ok(out)
    }

    /// Stores a reserved ECDSA signing key (`com.atproto.server.reserveSigningKey`).
    pub fn insert_reserved_signing_key(
        &self,
        did_key: &str,
        signing_key_enc: &[u8],
    ) -> PdsResult<()> {
        let now = Datetime::now();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO reserved_signing_keys (did_key, signing_key_enc, created_at)
             VALUES (?1, ?2, ?3)",
            params![did_key, signing_key_enc, now.as_str()],
        )?;
        Ok(())
    }

    /// Reads raw stored private Bluesky actor preferences for `did`, returning `None` if never set.
    pub fn get_stored_preferences(&self, did: &Did) -> PdsResult<Option<Vec<Preferences>>> {
        self.with_reader(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT prefs_json FROM preferences WHERE did = ?1",
                    params![did.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            match raw {
                Some(json_str) => Ok(Some(serde_json::from_str(&json_str)?)),
                None => Ok(None),
            }
        })
    }

    /// Reads private Bluesky actor preferences for `did`.
    pub fn get_preferences(&self, did: &Did) -> PdsResult<Vec<Preferences>> {
        Ok(self.get_stored_preferences(did)?.unwrap_or_default())
    }

    /// Saves private Bluesky actor preferences for `did`.
    pub fn put_preferences(&self, did: &Did, prefs: &[Preferences]) -> PdsResult<()> {
        let json_str = serde_json::to_string(prefs)?;
        let now = Datetime::now();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO preferences (did, prefs_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(did) DO UPDATE SET prefs_json = excluded.prefs_json, updated_at = excluded.updated_at",
            params![did.as_str(), json_str, now.as_str()],
        )?;
        Ok(())
    }

    /// Stores a moderation report (`com.atproto.moderation.createReport`).
    pub fn insert_moderation_report(
        &self,
        reason_type: ModerationReasonType,
        reason: Option<String>,
        subject: ReportSubject,
        reported_by: Did,
    ) -> PdsResult<CreateReportOutput> {
        let created_at = Datetime::now();
        let subject_json = serde_json::to_string(&subject)?;
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO moderation_reports (reason_type, reason, subject_json, reported_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                reason_type.as_str(),
                reason.as_deref(),
                subject_json,
                reported_by.as_str(),
                created_at.as_str(),
            ],
        )?;
        let id = conn.last_insert_rowid();
        Ok(CreateReportOutput {
            id,
            reason_type,
            reason,
            subject,
            reported_by,
            created_at,
        })
    }

    /// Looks up a bot account link by `bot_user_id`.
    pub fn get_bot_account_link(&self, bot_user_id: &str) -> PdsResult<Option<BotAccountLinkRow>> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT bot_user_id, owner_did, did FROM bot_account_links WHERE bot_user_id = ?1",
                params![bot_user_id],
                |row| {
                    let owner_s: String = row.get(1)?;
                    let did_s: String = row.get(2)?;
                    let owner_did = Did::parse(&owner_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let did = Did::parse(&did_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(BotAccountLinkRow {
                        bot_user_id: row.get(0)?,
                        owner_did,
                        did,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Persists a bot user ID -> ATProto DID link.
    pub fn insert_bot_account_link(
        &self,
        bot_user_id: &str,
        owner_did: &Did,
        did: &Did,
    ) -> PdsResult<()> {
        let now = Datetime::from_utc(Utc::now());
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO bot_account_links (bot_user_id, owner_did, did, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![bot_user_id, owner_did.as_str(), did.as_str(), now.as_str()],
        )?;
        Ok(())
    }
}
