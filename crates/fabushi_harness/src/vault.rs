//! Unified OS keyring provider (`OsKeyringProvider`) and AEAD-capable [`SecretStore`].
//!
//! Security guarantees:
//! - Wraps `keyring` v3 native backends (macOS Keychain / Windows Credential Manager /
//!   Linux Secret Service).
//! - Writes strictly to `com.fabushi.harness*` while supporting read-only dual-read fallback
//!   from legacy `com.gpui-telegram.*` service IDs (with optional non-destructive migration).
//! - Production constructors NEVER silently fall back to ephemeral in-memory keys; if the OS
//!   keyring is unavailable, they fail loudly with [`VaultError::KeyringUnavailable`].
//! - An in-memory backend (`InMemoryKeyringForTest`) exists strictly under `#[cfg(test)]`.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use parking_lot::Mutex;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::brand::KeyringServicePolicy;

const MASTER_KEY_BYTES: usize = 32;
const AEAD_NONCE_BYTES: usize = 12;
const AEAD_TAG_BYTES: usize = 16;

/// Errors produced by [`OsKeyringProvider`] and [`SecretStore`].
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("OS keyring is unavailable: {0}")]
    KeyringUnavailable(String),
    #[error("secret account identifier cannot be empty")]
    InvalidAccount,
    #[error("corrupt secret key encoding: {0}")]
    CorruptKeyMaterial(String),
    #[error("cryptographic RNG failure: {0}")]
    EntropyFailure(String),
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD decryption or authentication failed")]
    DecryptFailed,
}

/// Low-level keyring backend abstraction implemented by [`OsKeyringProvider`].
pub trait KeyringBackend: Send + Sync {
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, VaultError>;
    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<(), VaultError>;
    fn delete_secret(&self, service: &str, account: &str) -> Result<(), VaultError>;
}

/// Native OS Keyring provider (`keyring` v3: Keychain / Credential Manager / Secret Service).
///
/// Never degrades silently to an ephemeral in-memory key.
#[derive(Debug, Default)]
pub struct OsKeyringProvider {
    lock: Mutex<()>,
}

impl OsKeyringProvider {
    pub fn new() -> Self {
        Self {
            lock: Mutex::new(()),
        }
    }
}

impl KeyringBackend for OsKeyringProvider {
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, VaultError> {
        let _guard = self.lock.lock();
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| VaultError::KeyringUnavailable(format!("entry open failed: {e}")))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(VaultError::KeyringUnavailable(format!(
                "failed reading `{service}/{account}`: {e}"
            ))),
        }
    }

    fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<(), VaultError> {
        let _guard = self.lock.lock();
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| VaultError::KeyringUnavailable(format!("entry open failed: {e}")))?;
        entry.set_password(secret).map_err(|e| {
            VaultError::KeyringUnavailable(format!("failed writing `{service}/{account}`: {e}"))
        })
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), VaultError> {
        let _guard = self.lock.lock();
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| VaultError::KeyringUnavailable(format!("entry open failed: {e}")))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(VaultError::KeyringUnavailable(format!(
                "failed deleting `{service}/{account}`: {e}"
            ))),
        }
    }
}

/// Indicates whether a secret was loaded from the canonical Fabushi service or a legacy fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretOrigin {
    Primary(String),
    Legacy {
        legacy_service: String,
        migrated_to_primary: bool,
    },
}

/// Result of reading a secret through [`SecretStore`].
#[derive(Debug)]
pub struct SecretReadResult {
    pub secret: Zeroizing<String>,
    pub origin: SecretOrigin,
}

/// High-level secret store enforcing Fabushi service branding, legacy dual-read fallback,
/// 256-bit master-key lifecycle, and ChaCha20-Poly1305 AEAD helpers.
pub struct SecretStore<B: KeyringBackend = OsKeyringProvider> {
    backend: B,
    policy: KeyringServicePolicy,
    lock: Mutex<()>,
}

impl SecretStore<OsKeyringProvider> {
    /// Opens a production secret store backed strictly by the native OS keyring.
    pub fn open_os_keyring(policy: KeyringServicePolicy) -> Self {
        Self::with_backend(OsKeyringProvider::new(), policy)
    }

    /// Opens the default `com.fabushi.harness` OS keyring store.
    pub fn open_default_os_keyring() -> Self {
        Self::open_os_keyring(KeyringServicePolicy::harness_default())
    }
}

impl<B: KeyringBackend> SecretStore<B> {
    pub fn with_backend(backend: B, policy: KeyringServicePolicy) -> Self {
        Self {
            backend,
            policy,
            lock: Mutex::new(()),
        }
    }

    pub fn policy(&self) -> &KeyringServicePolicy {
        &self.policy
    }

    /// Writes `secret` strictly into the primary `com.fabushi.harness*` keyring service.
    pub fn set_secret(&self, account: &str, secret: &str) -> Result<(), VaultError> {
        let account = normalize_account(account)?;
        let _guard = self.lock.lock();
        self.backend
            .set_secret(self.policy.primary_service(), account, secret)
    }

    /// Reads a secret, trying the primary `com.fabushi.harness*` service first and falling back
    /// read-only to legacy `com.gpui-telegram.*` services.
    ///
    /// When `migrate_to_primary` is `true` and a legacy entry is found, it is copied into the
    /// primary service without destructively deleting the legacy entry.
    pub fn get_secret(
        &self,
        account: &str,
        migrate_to_primary: bool,
    ) -> Result<Option<SecretReadResult>, VaultError> {
        let account = normalize_account(account)?;
        let _guard = self.lock.lock();
        self.get_secret_locked(account, migrate_to_primary)
    }

    /// Deletes a secret from the primary `com.fabushi.harness*` service (leaving legacy read-only entries untouched).
    pub fn delete_primary_secret(&self, account: &str) -> Result<(), VaultError> {
        let account = normalize_account(account)?;
        let _guard = self.lock.lock();
        self.backend
            .delete_secret(self.policy.primary_service(), account)
    }

    /// Loads an existing 256-bit master key (dual-reading legacy services with optional migration)
    /// or generates and persists a new cryptographic 256-bit key in the primary keyring service.
    ///
    /// Legacy key material is strictly decoded and validated BEFORE any migration write to the
    /// primary `com.fabushi.harness*` service so corrupt legacy entries never poison primary.
    pub fn load_or_create_master_key(
        &self,
        account: &str,
        migrate_legacy: bool,
    ) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, VaultError> {
        let account = normalize_account(account)?;
        let _guard = self.lock.lock();

        if let Some(found) = self.get_secret_locked(account, false)? {
            let key = decode_hex_master_key(&found.secret)?;
            if migrate_legacy && matches!(found.origin, SecretOrigin::Legacy { .. }) {
                let canonical_hex = Zeroizing::new(hex::encode(&*key));
                self.backend
                    .set_secret(self.policy.primary_service(), account, &canonical_hex)?;
            }
            return Ok(key);
        }

        let mut key = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
        getrandom::getrandom(&mut *key).map_err(|e| VaultError::EntropyFailure(e.to_string()))?;
        if key.iter().all(|&b| b == 0) {
            return Err(VaultError::EntropyFailure(
                "CSPRNG produced all-zero master key".to_string(),
            ));
        }
        let encoded = Zeroizing::new(hex::encode(&*key));
        self.backend
            .set_secret(self.policy.primary_service(), account, &encoded)?;
        Ok(key)
    }

    /// Encrypts `plaintext` using ChaCha20-Poly1305 with a fresh random 96-bit nonce and `aad`.
    /// Output format: `nonce (12 bytes) || ciphertext_with_tag`.
    pub fn seal_bytes(
        master_key: &[u8; MASTER_KEY_BYTES],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, VaultError> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(master_key));
        let mut nonce_bytes = [0u8; AEAD_NONCE_BYTES];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| VaultError::EntropyFailure(e.to_string()))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| VaultError::EncryptFailed)?;

        let mut out = Vec::with_capacity(AEAD_NONCE_BYTES + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypts and authenticates a blob produced by [`Self::seal_bytes`].
    pub fn open_bytes(
        master_key: &[u8; MASTER_KEY_BYTES],
        aad: &[u8],
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        if sealed.len() < AEAD_NONCE_BYTES + AEAD_TAG_BYTES {
            return Err(VaultError::DecryptFailed);
        }
        let (nonce_bytes, ciphertext) = sealed.split_at(AEAD_NONCE_BYTES);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(master_key));
        let plain = cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| VaultError::DecryptFailed)?;
        Ok(Zeroizing::new(plain))
    }

    fn get_secret_locked(
        &self,
        account: &str,
        migrate_to_primary: bool,
    ) -> Result<Option<SecretReadResult>, VaultError> {
        let primary = self.policy.primary_service();
        if let Some(secret) = self.backend.get_secret(primary, account)? {
            return Ok(Some(SecretReadResult {
                secret,
                origin: SecretOrigin::Primary(primary.to_string()),
            }));
        }

        for legacy in self.policy.legacy_services() {
            if let Some(secret) = self.backend.get_secret(legacy, account)? {
                let migrated_to_primary = if migrate_to_primary {
                    self.backend.set_secret(primary, account, &secret)?;
                    true
                } else {
                    false
                };
                return Ok(Some(SecretReadResult {
                    secret,
                    origin: SecretOrigin::Legacy {
                        legacy_service: legacy.clone(),
                        migrated_to_primary,
                    },
                }));
            }
        }

        Ok(None)
    }
}

fn normalize_account(account: &str) -> Result<&str, VaultError> {
    let trimmed = account.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        Err(VaultError::InvalidAccount)
    } else {
        Ok(trimmed)
    }
}

fn decode_hex_master_key(raw: &str) -> Result<Zeroizing<[u8; MASTER_KEY_BYTES]>, VaultError> {
    let decoded = Zeroizing::new(
        hex::decode(raw.trim()).map_err(|e| VaultError::CorruptKeyMaterial(e.to_string()))?,
    );
    if decoded.len() != MASTER_KEY_BYTES {
        return Err(VaultError::CorruptKeyMaterial(format!(
            "expected {MASTER_KEY_BYTES} bytes, got {}",
            decoded.len()
        )));
    }
    if decoded.iter().all(|&b| b == 0) {
        return Err(VaultError::CorruptKeyMaterial(
            "all-zero master key material rejected".to_string(),
        ));
    }
    let mut key = Zeroizing::new([0u8; MASTER_KEY_BYTES]);
    key.copy_from_slice(&decoded);
    Ok(key)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    /// Strictly `#[cfg(test)]`-only in-memory keyring backend for deterministic unit testing.
    #[derive(Clone, Default)]
    pub(crate) struct InMemoryKeyringForTest {
        entries: Arc<Mutex<HashMap<(String, String), String>>>,
        unavailable_reason: Arc<Mutex<Option<String>>>,
        write_failure_reason: Arc<Mutex<Option<String>>>,
    }

    impl InMemoryKeyringForTest {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
            let store = Self::new();
            *store.unavailable_reason.lock() = Some(reason.into());
            store
        }

        pub(crate) fn set_write_failure(&self, reason: Option<&str>) {
            *self.write_failure_reason.lock() = reason.map(str::to_string);
        }

        pub(crate) fn seed(&self, service: &str, account: &str, secret: &str) {
            self.entries.lock().insert(
                (service.to_string(), account.to_string()),
                secret.to_string(),
            );
        }

        pub(crate) fn contains(&self, service: &str, account: &str) -> bool {
            self.entries
                .lock()
                .contains_key(&(service.to_string(), account.to_string()))
        }
    }

    impl KeyringBackend for InMemoryKeyringForTest {
        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<String>>, VaultError> {
            if let Some(reason) = self.unavailable_reason.lock().clone() {
                return Err(VaultError::KeyringUnavailable(reason));
            }
            Ok(self
                .entries
                .lock()
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .map(Zeroizing::new))
        }

        fn set_secret(&self, service: &str, account: &str, secret: &str) -> Result<(), VaultError> {
            if let Some(reason) = self.unavailable_reason.lock().clone() {
                return Err(VaultError::KeyringUnavailable(reason));
            }
            if let Some(reason) = self.write_failure_reason.lock().clone() {
                return Err(VaultError::KeyringUnavailable(reason));
            }
            self.entries.lock().insert(
                (service.to_string(), account.to_string()),
                secret.to_string(),
            );
            Ok(())
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), VaultError> {
            if let Some(reason) = self.unavailable_reason.lock().clone() {
                return Err(VaultError::KeyringUnavailable(reason));
            }
            self.entries
                .lock()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::InMemoryKeyringForTest;
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn dual_reads_legacy_service_and_migrates_non_destructively_to_fabushi() {
        let backend = InMemoryKeyringForTest::new();
        backend.seed("com.gpui-telegram.orca", "master-key", &"ab".repeat(32));

        let store =
            SecretStore::with_backend(backend.clone(), KeyringServicePolicy::harness_default());
        let found = store
            .get_secret("master-key", true)
            .expect("read secret")
            .expect("found");
        assert_eq!(
            found.origin,
            SecretOrigin::Legacy {
                legacy_service: "com.gpui-telegram.orca".to_string(),
                migrated_to_primary: true,
            }
        );
        // Primary now contains the migrated entry, and legacy remains untouched.
        assert!(backend.contains("com.fabushi.harness", "master-key"));
        assert!(backend.contains("com.gpui-telegram.orca", "master-key"));

        // Subsequent reads resolve directly from primary.
        let second = store
            .get_secret("master-key", false)
            .expect("read second")
            .expect("found second");
        assert_eq!(
            second.origin,
            SecretOrigin::Primary("com.fabushi.harness".to_string())
        );
    }

    #[test]
    fn master_key_persists_across_store_restarts_and_seals_aead() {
        let backend = InMemoryKeyringForTest::new();
        let store1 =
            SecretStore::with_backend(backend.clone(), KeyringServicePolicy::harness_default());
        let key1 = store1
            .load_or_create_master_key("vault-master", true)
            .expect("create key");
        let sealed =
            SecretStore::<InMemoryKeyringForTest>::seal_bytes(&key1, b"ctx:v1", b"top-secret")
                .expect("seal");

        // Simulate restart with a fresh SecretStore attached to the same persistent keyring.
        let store2 = SecretStore::with_backend(backend, KeyringServicePolicy::harness_default());
        let key2 = store2
            .load_or_create_master_key("vault-master", true)
            .expect("reload key");
        assert_eq!(*key1, *key2);

        let opened = SecretStore::<InMemoryKeyringForTest>::open_bytes(&key2, b"ctx:v1", &sealed)
            .expect("open");
        assert_eq!(opened.as_slice(), b"top-secret");

        // Wrong AAD or tampered ciphertext must fail authentication.
        assert!(matches!(
            SecretStore::<InMemoryKeyringForTest>::open_bytes(&key2, b"ctx:wrong", &sealed),
            Err(VaultError::DecryptFailed)
        ));
    }

    #[test]
    fn unavailable_keyring_fails_loudly_without_memory_fallback() {
        let broken = InMemoryKeyringForTest::unavailable("headless dbus secret-service offline");
        let store = SecretStore::with_backend(broken, KeyringServicePolicy::harness_default());
        let err = store
            .load_or_create_master_key("vault-master", true)
            .expect_err("must fail loudly");
        assert!(matches!(err, VaultError::KeyringUnavailable(_)));
    }

    #[test]
    fn corrupt_legacy_master_key_fails_without_poisoning_primary_keyring() {
        let backend = InMemoryKeyringForTest::new();
        backend.seed("com.gpui-telegram.orca", "vault-master", "not-valid-hex!!!");

        let store =
            SecretStore::with_backend(backend.clone(), KeyringServicePolicy::harness_default());
        let err = store
            .load_or_create_master_key("vault-master", true)
            .expect_err("corrupt legacy key must fail");
        assert!(matches!(err, VaultError::CorruptKeyMaterial(_)));
        assert!(
            !backend.contains("com.fabushi.harness", "vault-master"),
            "corrupt legacy key must NEVER be migrated into primary keyring"
        );
    }

    #[test]
    fn all_zero_master_key_and_control_char_accounts_are_rejected() {
        let backend = InMemoryKeyringForTest::new();
        backend.seed("com.fabushi.harness", "zero-key", &"00".repeat(32));
        let store = SecretStore::with_backend(backend, KeyringServicePolicy::harness_default());

        assert!(matches!(
            store.load_or_create_master_key("zero-key", false),
            Err(VaultError::CorruptKeyMaterial(_))
        ));
        for bad_account in ["", "   ", "acct\0evil", "acct\ninject", "acct\rbad"] {
            assert!(
                matches!(
                    store.set_secret(bad_account, "secret"),
                    Err(VaultError::InvalidAccount)
                ),
                "expected InvalidAccount for `{bad_account:?}`"
            );
        }
    }

    #[test]
    fn concurrent_master_key_creation_converges_on_single_key() {
        let backend = InMemoryKeyringForTest::new();
        let store = Arc::new(SecretStore::with_backend(
            backend,
            KeyringServicePolicy::harness_default(),
        ));
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = Arc::clone(&store);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                *s.load_or_create_master_key("shared-master", true)
                    .expect("load_or_create")
            }));
        }
        let keys: Vec<[u8; MASTER_KEY_BYTES]> = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect();
        for k in &keys[1..] {
            assert_eq!(k, &keys[0], "all concurrent callers must observe one master key");
        }
    }

    #[test]
    fn aead_handles_zero_byte_plaintext_and_rejects_truncated_ciphertexts() {
        let key = [0x42u8; MASTER_KEY_BYTES];
        let sealed = SecretStore::<InMemoryKeyringForTest>::seal_bytes(&key, b"aad", b"")
            .expect("seal empty");
        assert_eq!(sealed.len(), AEAD_NONCE_BYTES + AEAD_TAG_BYTES);
        let opened = SecretStore::<InMemoryKeyringForTest>::open_bytes(&key, b"aad", &sealed)
            .expect("open empty");
        assert!(opened.is_empty());

        for cut in 0..sealed.len() {
            assert!(
                matches!(
                    SecretStore::<InMemoryKeyringForTest>::open_bytes(&key, b"aad", &sealed[..cut]),
                    Err(VaultError::DecryptFailed)
                ),
                "truncated blob of length {cut} must fail decryption"
            );
        }
    }

    #[test]
    fn legacy_migration_write_failure_fails_closed_loudly() {
        let backend = InMemoryKeyringForTest::new();
        backend.seed("com.gpui-telegram.orca", "vault-master", &"cd".repeat(32));
        backend.set_write_failure(Some("keyring locked / write denied"));

        let store = SecretStore::with_backend(backend, KeyringServicePolicy::harness_default());
        let err = store
            .load_or_create_master_key("vault-master", true)
            .expect_err("migration write failure must fail closed");
        assert!(matches!(err, VaultError::KeyringUnavailable(_)));
    }
}
