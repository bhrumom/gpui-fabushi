//! Authenticated user-scoped credential export and conflict-safe batch import
//! (supporting OpenCode `CredentialsExportPayload` and legacy `auth.json`)
//! preserving existing active selections.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use fabushi_harness::gateway::ExportedCredentialRecord;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::UserId;
use rusqlite::{OptionalExtension, params};

use crate::db::{ServerDatabase, SqliteResultExt};

use super::store::{
    ImportBatchOutcome, ImportCredentialItem, RawCredentialRow, SELECT_CRED_COLS, build_summary,
    decrypt_credential_value, encrypt_credential_value, load_raw_rows,
    normalize_stored_integration_id, parse_metadata_json, read_raw_row, value_fingerprint,
};

pub fn export_user_credentials(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
) -> Result<Vec<ExportedCredentialRecord>> {
    let rows = load_raw_rows(db, user_id, None)?;
    let mut records = Vec::with_capacity(rows.len());
    for raw in rows {
        let value = decrypt_credential_value(
            key,
            raw.user_id,
            &raw.credential_id,
            &raw.integration_id,
            &raw.encrypted_payload,
        )?;
        records.push(ExportedCredentialRecord {
            credential_id: raw.credential_id,
            integration_id: raw.integration_id,
            label: raw.label,
            method_id: raw.method_id,
            active: raw.active,
            value,
            metadata: parse_metadata_json(&raw.metadata_json),
            created_at_ms: raw.created_at_ms,
            updated_at_ms: raw.updated_at_ms,
        });
    }
    Ok(records)
}

pub fn import_credentials_batch(
    db: &ServerDatabase,
    key: &[u8; 32],
    user_id: UserId,
    items: Vec<ImportCredentialItem>,
) -> Result<ImportBatchOutcome> {
    let now_ms = Utc::now().timestamp_millis();
    db.pool().with_transaction(|tx| {
        let sql = format!("SELECT {SELECT_CRED_COLS} FROM provider_credentials WHERE user_id = ?1");
        let mut stmt = tx.prepare(&sql).map_db()?;
        let existing_rows = stmt
            .query_map(params![user_id.0 as i64], read_raw_row)
            .map_db()?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_db()?;
        drop(stmt);

        let mut existing_user_ids: HashSet<String> = HashSet::new();
        let mut existing_fingerprints: HashSet<String> = HashSet::new();
        let mut has_active_for_integration: HashMap<String, bool> = HashMap::new();
        for raw in &existing_rows {
            existing_user_ids.insert(raw.credential_id.clone());
            if raw.active {
                has_active_for_integration.insert(raw.integration_id.clone(), true);
            }
            if let Ok(val) = decrypt_credential_value(
                key,
                raw.user_id,
                &raw.credential_id,
                &raw.integration_id,
                &raw.encrypted_payload,
            ) {
                existing_fingerprints.insert(value_fingerprint(
                    &raw.integration_id,
                    &raw.method_id,
                    &val,
                ));
            }
        }

        let mut imported = Vec::new();
        let mut imported_ids = Vec::new();
        let mut skipped_ids = Vec::new();
        let mut touched_integrations: HashSet<String> = HashSet::new();

        for item in items {
            let integration_id = normalize_stored_integration_id(&item.integration_id);
            let fp = value_fingerprint(&integration_id, &item.method_id, &item.value);

            // Conflict check: same user's credential_id OR identical secret fingerprint.
            if let Some(ref incoming_id) = item.credential_id
                && existing_user_ids.contains(incoming_id)
            {
                skipped_ids.push(incoming_id.clone());
                continue;
            }
            if existing_fingerprints.contains(&fp) {
                skipped_ids.push(
                    item.credential_id
                        .unwrap_or_else(|| format!("{integration_id}:{}", item.method_id)),
                );
                continue;
            }

            // Avoid PK collision if another tenant owns the same credential_id.
            let credential_id =
                match item.credential_id.filter(|s| !s.trim().is_empty()) {
                    Some(candidate) => {
                        let exists_globally: i64 = tx.query_row(
                            "SELECT COUNT(1) FROM provider_credentials WHERE credential_id = ?1",
                            params![&candidate],
                            |r| r.get(0),
                        ).map_db()?;
                        if exists_globally > 0 {
                            format!("cred_{}", uuid::Uuid::new_v4().simple())
                        } else {
                            candidate
                        }
                    }
                    None => format!("cred_{}", uuid::Uuid::new_v4().simple()),
                };

            let label = if item.label.trim().is_empty() {
                format!("{integration_id} ({})", item.method_id)
            } else {
                item.label.trim().to_string()
            };
            let value_kind = item.value.kind_str().to_string();
            let encrypted_payload = encrypt_credential_value(
                key,
                user_id,
                &credential_id,
                &integration_id,
                &item.value,
            )?;
            let metadata_json = serde_json::to_string(&item.metadata)
                .map_err(|e| TelegramError::Validation(format!("invalid metadata: {e}")))?;

            // Preserve any existing destination active selection!
            let already_has_active = has_active_for_integration
                .get(&integration_id)
                .copied()
                .unwrap_or(false);
            let active = !already_has_active && item.active;
            if active {
                has_active_for_integration.insert(integration_id.clone(), true);
            }

            let created_at_ms = item.created_at_ms.filter(|&t| t > 0).unwrap_or(now_ms);
            let updated_at_ms = item.updated_at_ms.filter(|&t| t > 0).unwrap_or(now_ms);

            tx.execute(
                "INSERT INTO provider_credentials (
                    credential_id, user_id, integration_id, label, value_kind, method_id,
                    encrypted_payload, metadata_json, active, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &credential_id,
                    user_id.0 as i64,
                    &integration_id,
                    &label,
                    &value_kind,
                    &item.method_id,
                    &encrypted_payload,
                    &metadata_json,
                    if active { 1i64 } else { 0i64 },
                    created_at_ms,
                    updated_at_ms,
                ],
            )
            .map_db()?;

            existing_user_ids.insert(credential_id.clone());
            existing_fingerprints.insert(fp);
            touched_integrations.insert(integration_id.clone());
            imported_ids.push(credential_id.clone());

            let raw = RawCredentialRow {
                credential_id,
                user_id,
                integration_id,
                label,
                value_kind,
                method_id: item.method_id,
                encrypted_payload,
                metadata_json,
                active,
                created_at_ms,
                updated_at_ms,
            };
            imported.push(build_summary(&raw, Some(&item.value)));
        }

        // For any touched integration that still has no active credential (e.g. legacy auth.json),
        // promote its newest credential to active.
        for int_id in touched_integrations {
            if !has_active_for_integration
                .get(&int_id)
                .copied()
                .unwrap_or(false)
            {
                let newest_id: Option<String> = tx
                    .query_row(
                        "SELECT credential_id FROM provider_credentials \
                         WHERE user_id = ?1 AND integration_id = ?2 \
                         ORDER BY created_at_ms DESC, credential_id DESC LIMIT 1",
                        params![user_id.0 as i64, &int_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_db()?;
                if let Some(fid) = newest_id {
                    tx.execute(
                        "UPDATE provider_credentials SET active = 1, updated_at_ms = ?1 \
                         WHERE user_id = ?2 AND credential_id = ?3",
                        params![now_ms, user_id.0 as i64, &fid],
                    )
                    .map_db()?;
                    if let Some(summary) = imported.iter_mut().find(|s| s.credential_id == fid) {
                        summary.active = true;
                    }
                }
            }
        }

        let imported_count = imported_ids.len();
        let skipped_count = skipped_ids.len();
        Ok(ImportBatchOutcome {
            imported,
            imported_ids,
            skipped_ids,
            imported_count,
            skipped_count,
        })
    })
}
