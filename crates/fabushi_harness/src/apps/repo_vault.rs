//! E2EE Developer Ed25519 Signing Key Vault Sync Envelope (`fabushi_harness::apps::repo_vault`).
//!
//! Exports and imports the developer's Ed25519 MiniApp signing key in a canonical JSON record
//! suitable for client-side E2EE encryption inside Fabushi `UserVault` (zero server plaintext).
//! Local persistence strictly uses OS Keyring or explicit `0600` owner-only keyfiles via
//! [`DeveloperSigningKeyStore`] — never in-memory or ephemeral keys.

use chrono::Utc;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use super::package::signing_key_from_hex;
use super::repo::RepoError;
use super::reviewer::{DeveloperSigningKey, DeveloperSigningKeyStore};

/// Canonical `UserVault` category used to store the E2EE developer Ed25519 signing key record.
pub const USER_VAULT_DEVELOPER_KEY_CATEGORY: &str = "developer_keys";

/// Canonical `UserVault` item name for the Fabushi MiniApp Ed25519 developer signing key.
pub const USER_VAULT_DEVELOPER_KEY_NAME: &str = "fabushi_miniapp_ed25519_v1";

/// Current schema version for [`DeveloperSigningKeyVaultRecord`].
pub const DEVELOPER_KEY_VAULT_SCHEMA_VERSION: u32 = 1;

/// Serializable E2EE vault payload containing a developer's Ed25519 signing key material.
///
/// Always encrypt this payload client-side via `UserVault` before uploading to any server.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeveloperSigningKeyVaultRecord {
    pub schema_version: u32,
    pub key_id: String,
    pub public_key_hex: String,
    pub signing_key_hex: String,
    pub created_at: String,
}

impl std::fmt::Debug for DeveloperSigningKeyVaultRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeveloperSigningKeyVaultRecord")
            .field("schema_version", &self.schema_version)
            .field("key_id", &self.key_id)
            .field("public_key_hex", &self.public_key_hex)
            .field("signing_key_hex", &"<redacted>")
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl Drop for DeveloperSigningKeyVaultRecord {
    fn drop(&mut self) {
        self.signing_key_hex.zeroize();
    }
}

/// Loads (or creates) the developer's Ed25519 signing key from `store` and packages it into a
/// canonical [`DeveloperSigningKeyVaultRecord`] ready for E2EE `UserVault` encryption.
pub fn export_developer_key_for_vault(
    store: &DeveloperSigningKeyStore,
    user_id: &str,
) -> Result<DeveloperSigningKeyVaultRecord, RepoError> {
    let dev_key = store.load_or_create_signing_key(user_id)?;
    let signing_key_hex = hex::encode(dev_key.signing_key().to_bytes());
    Ok(DeveloperSigningKeyVaultRecord {
        schema_version: DEVELOPER_KEY_VAULT_SCHEMA_VERSION,
        key_id: dev_key.key_id,
        public_key_hex: dev_key.public_key_hex,
        signing_key_hex,
        created_at: Utc::now().to_rfc3339(),
    })
}

/// Cryptographically validates that a [`DeveloperSigningKeyVaultRecord`] has a supported schema
/// version and that its `signing_key_hex` derives the exact declared `public_key_hex` and `key_id`.
pub fn validate_developer_key_vault_record(
    record: &DeveloperSigningKeyVaultRecord,
) -> Result<(SigningKey, DeveloperSigningKey), RepoError> {
    if record.schema_version != DEVELOPER_KEY_VAULT_SCHEMA_VERSION {
        return Err(RepoError::VaultSync(format!(
            "unsupported developer key vault schemaVersion {} (expected {})",
            record.schema_version, DEVELOPER_KEY_VAULT_SCHEMA_VERSION
        )));
    }
    let signing_key = signing_key_from_hex(&record.signing_key_hex)
        .map_err(|e| RepoError::VaultSync(format!("invalid Ed25519 signingKeyHex: {e}")))?;
    let derived = DeveloperSigningKey::from_signing_key(signing_key.clone());

    let provided_pub = record.public_key_hex.trim().to_ascii_lowercase();
    let expected_pub = derived.public_key_hex.to_ascii_lowercase();
    let pub_matches = provided_pub.len() == expected_pub.len()
        && bool::from(provided_pub.as_bytes().ct_eq(expected_pub.as_bytes()));
    if !pub_matches {
        return Err(RepoError::VaultSync(
            "vault record publicKeyHex does not match Ed25519 signingKeyHex".to_string(),
        ));
    }

    if record.key_id.trim() != derived.key_id {
        return Err(RepoError::VaultSync(format!(
            "vault record keyId `{}` does not match derived keyId `{}`",
            record.key_id, derived.key_id
        )));
    }

    Ok((signing_key, derived))
}

/// Validates an E2EE-decrypted [`DeveloperSigningKeyVaultRecord`] and persists the verified Ed25519
/// key into `store` (OS Keyring or explicit `0600` owner-only keyfile — strictly fail-closed).
pub fn import_developer_key_from_vault(
    store: &DeveloperSigningKeyStore,
    user_id: &str,
    record: &DeveloperSigningKeyVaultRecord,
) -> Result<DeveloperSigningKey, RepoError> {
    let (signing_key, _) = validate_developer_key_vault_record(record)?;
    let persisted = store.import_signing_key(user_id, &signing_key)?;
    Ok(persisted)
}
