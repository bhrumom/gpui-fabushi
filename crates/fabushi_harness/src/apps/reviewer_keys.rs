//! Fail-closed Developer Ed25519 signing key store for MiniApp packaging and
//! Official Local AI Review attestations.
//!
//! Security guarantees (AGENTS.md / H3):
//! - Primary backend: Native OS Keyring (`OsKeyringProvider`) under service
//!   `com.fabushi.developer-signing.<user_id>`.
//! - Explicit isolated fallback (for headless Linux/CI hosts without a Secret Service daemon):
//!   owner-only `0600` keyfile under `~/.fabushi/keys/`.
//! - NEVER silently degrades to an ephemeral in-memory key; fails closed if neither
//!   persistent backend is available.

use std::fs;
use std::path::{Path, PathBuf};

use ed25519_dalek::{SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use super::package::{generate_ed25519_keypair, signing_key_from_hex};
use super::reviewer::ReviewerError;
use crate::atomic_io::write_file_atomic;
use crate::brand::BrandConfigPaths;
use crate::vault::{KeyringBackend, OsKeyringProvider};

const DEVELOPER_KEYRING_SERVICE_PREFIX: &str = "com.fabushi.developer-signing";
const DEVELOPER_KEYRING_ACCOUNT: &str = "ed25519-signing-key-v1";

/// Loaded developer Ed25519 signing key pair with deterministic `key_id`.
#[derive(Clone)]
pub struct DeveloperSigningKey {
    pub key_id: String,
    pub public_key_hex: String,
    signing_key: SigningKey,
}

impl std::fmt::Debug for DeveloperSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeveloperSigningKey")
            .field("key_id", &self.key_id)
            .field("public_key_hex", &self.public_key_hex)
            .field("signing_key", &"<redacted>")
            .finish()
    }
}

impl DeveloperSigningKey {
    pub fn from_signing_key(signing_key: SigningKey) -> Self {
        let vk = signing_key.verifying_key();
        let public_key_hex = hex::encode(vk.to_bytes());
        let key_id = key_id_for_verifying_key(&vk);
        Self {
            key_id,
            public_key_hex,
            signing_key,
        }
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }
}

/// Derives a stable, collision-resistant developer key ID (`dev-ed25519-<16-hex>`).
pub fn key_id_for_verifying_key(vk: &VerifyingKey) -> String {
    let pub_hex = hex::encode(vk.to_bytes());
    format!("dev-ed25519-{}", &pub_hex[..16])
}

/// Persistent developer signing key store backed by OS Keyring with explicit `0600` keyfile fallback.
pub struct DeveloperSigningKeyStore {
    os_keyring: OsKeyringProvider,
    use_os_keyring: bool,
    fallback_keys_dir: Option<PathBuf>,
}

impl DeveloperSigningKeyStore {
    /// Opens the canonical store: OS Keyring (`com.fabushi.developer-signing.<user_id>`)
    /// with explicit `0600` keyfile fallback under `~/.fabushi/keys/`.
    pub fn open_default() -> Result<Self, ReviewerError> {
        let fallback_keys_dir = BrandConfigPaths::detect()
            .map(|paths| paths.primary_file_for_write("keys"));
        Ok(Self {
            os_keyring: OsKeyringProvider::new(),
            use_os_keyring: true,
            fallback_keys_dir,
        })
    }

    /// Opens a store trying OS Keyring first and falling back to an explicit `0600` directory.
    pub fn with_fallback_keys_dir(keys_dir: impl Into<PathBuf>) -> Self {
        Self {
            os_keyring: OsKeyringProvider::new(),
            use_os_keyring: true,
            fallback_keys_dir: Some(keys_dir.into()),
        }
    }

    /// Opens a store strictly using an explicit `0600` owner-only keyfile directory (no host keyring call).
    pub fn with_isolated_keyfile_dir(keys_dir: impl Into<PathBuf>) -> Self {
        Self {
            os_keyring: OsKeyringProvider::new(),
            use_os_keyring: false,
            fallback_keys_dir: Some(keys_dir.into()),
        }
    }

    /// Loads an existing developer Ed25519 signing key for `user_id` or generates & persists one.
    ///
    /// Strictly fail-closed if neither OS Keyring nor the `0600` keyfile backend is usable.
    pub fn load_or_create_signing_key(
        &self,
        user_id: &str,
    ) -> Result<DeveloperSigningKey, ReviewerError> {
        let safe_uid = sanitize_user_id(user_id)?;
        let service = format!("{DEVELOPER_KEYRING_SERVICE_PREFIX}.{safe_uid}");

        if self.use_os_keyring {
            match self
                .os_keyring
                .get_secret(&service, DEVELOPER_KEYRING_ACCOUNT)
            {
                Ok(Some(secret_hex)) => {
                    let sk = signing_key_from_hex(&secret_hex)
                        .map_err(|e| ReviewerError::SigningKeyUnavailable(e.to_string()))?;
                    return Ok(DeveloperSigningKey::from_signing_key(sk));
                }
                Ok(None) => {
                    let (sk, _) = generate_ed25519_keypair()
                        .map_err(|e| ReviewerError::SigningKeyUnavailable(e.to_string()))?;
                    let secret_hex = Zeroizing::new(hex::encode(sk.to_bytes()));
                    if self
                        .os_keyring
                        .set_secret(&service, DEVELOPER_KEYRING_ACCOUNT, &secret_hex)
                        .is_ok()
                    {
                        return Ok(DeveloperSigningKey::from_signing_key(sk));
                    }
                }
                Err(_) => {
                    // Fall through to explicit 0600 isolated keyfile backend below.
                }
            }
        }

        let Some(ref keys_dir) = self.fallback_keys_dir else {
            return Err(ReviewerError::SigningKeyUnavailable(
                "OS keyring is unavailable and no isolated 0600 keyfile directory is configured"
                    .to_string(),
            ));
        };
        load_or_create_keyfile_0600(keys_dir, &safe_uid)
    }

    /// Persists an imported developer Ed25519 signing key for `user_id` into the OS Keyring
    /// or explicit `0600` keyfile backend (strictly fail-closed, never in-memory).
    pub fn import_signing_key(
        &self,
        user_id: &str,
        signing_key: &SigningKey,
    ) -> Result<DeveloperSigningKey, ReviewerError> {
        let safe_uid = sanitize_user_id(user_id)?;
        let service = format!("{DEVELOPER_KEYRING_SERVICE_PREFIX}.{safe_uid}");
        let secret_hex = Zeroizing::new(hex::encode(signing_key.to_bytes()));

        if self.use_os_keyring
            && self
                .os_keyring
                .set_secret(&service, DEVELOPER_KEYRING_ACCOUNT, &secret_hex)
                .is_ok()
        {
            return Ok(DeveloperSigningKey::from_signing_key(signing_key.clone()));
        }

        let Some(ref keys_dir) = self.fallback_keys_dir else {
            return Err(ReviewerError::SigningKeyUnavailable(
                "OS keyring is unavailable and no isolated 0600 keyfile directory is configured"
                    .to_string(),
            ));
        };
        write_keyfile_0600(keys_dir, &safe_uid, signing_key)?;
        Ok(DeveloperSigningKey::from_signing_key(signing_key.clone()))
    }
}

fn sanitize_user_id(raw: &str) -> Result<String, ReviewerError> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned.contains("..") || cleaned.len() > 64 {
        return Err(ReviewerError::SigningKeyUnavailable(format!(
            "invalid developer user_id `{raw}` for signing key isolation"
        )));
    }
    Ok(cleaned)
}

fn ensure_keys_dir_0700(keys_dir: &Path) -> Result<(), ReviewerError> {
    fs::create_dir_all(keys_dir).map_err(|e| {
        ReviewerError::SigningKeyUnavailable(format!(
            "failed to create isolated keys directory `{}`: {e}",
            keys_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(keys_dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_keyfile_0600(
    keys_dir: &Path,
    safe_uid: &str,
    signing_key: &SigningKey,
) -> Result<(), ReviewerError> {
    ensure_keys_dir_0700(keys_dir)?;
    let key_path = keys_dir.join(format!("developer-signing-{safe_uid}.ed25519.key"));
    if let Ok(meta) = fs::symlink_metadata(&key_path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(ReviewerError::SigningKeyUnavailable(
                "developer keyfile path must be a regular non-symlink file".to_string(),
            ));
        }
    }
    let secret_hex = Zeroizing::new(hex::encode(signing_key.to_bytes()));
    write_file_atomic(&key_path, secret_hex.as_bytes(), true).map_err(|e| {
        ReviewerError::SigningKeyUnavailable(format!(
            "failed to write 0600 developer keyfile `{}`: {e}",
            key_path.display()
        ))
    })
}

fn load_or_create_keyfile_0600(
    keys_dir: &Path,
    safe_uid: &str,
) -> Result<DeveloperSigningKey, ReviewerError> {
    ensure_keys_dir_0700(keys_dir)?;

    let key_path = keys_dir.join(format!("developer-signing-{safe_uid}.ed25519.key"));
    if key_path.exists() {
        let meta = fs::symlink_metadata(&key_path).map_err(|e| {
            ReviewerError::SigningKeyUnavailable(format!("cannot stat keyfile: {e}"))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(ReviewerError::SigningKeyUnavailable(
                "developer keyfile path must be a regular non-symlink file".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if (mode & 0o077) != 0 {
                return Err(ReviewerError::SigningKeyUnavailable(format!(
                    "refusing to read developer keyfile `{}` with overly broad permissions {mode:04o} (expected 0600)",
                    key_path.display()
                )));
            }
        }
        let raw = Zeroizing::new(fs::read_to_string(&key_path).map_err(|e| {
            ReviewerError::SigningKeyUnavailable(format!("cannot read developer keyfile: {e}"))
        })?);
        let sk = signing_key_from_hex(raw.trim())
            .map_err(|e| ReviewerError::SigningKeyUnavailable(e.to_string()))?;
        return Ok(DeveloperSigningKey::from_signing_key(sk));
    }

    let (sk, _) = generate_ed25519_keypair()
        .map_err(|e| ReviewerError::SigningKeyUnavailable(e.to_string()))?;
    write_keyfile_0600(keys_dir, safe_uid, &sk)?;
    Ok(DeveloperSigningKey::from_signing_key(sk))
}
