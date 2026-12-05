//! Cross-process flock + in-process single-flight OAuth credential refresh coordinator
//! (`OC-F18`), 60-second rotating-refresh-token retention cache, and E2EE `user_vault`
//! (`category = "ai_oauth"`) HKDF-SHA256 + ChaCha20-Poly1305 envelope helpers.

use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use chrono::Utc;
use fs2::FileExt;
use hkdf::Hkdf;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const REFRESH_EXPIRY_LEAD_MS: i64 = 5 * 60 * 1_000; // 5 minutes
pub const REFRESH_LOCK_TIMEOUT_MS: u64 = 30_000; // 30 seconds
pub const ROTATING_RETENTION_MS: i64 = 60_000; // 1 minute

pub const USER_VAULT_CATEGORY_AI_OAUTH: &str = "ai_oauth";
pub const USER_VAULT_ITEM_HKDF_SALT: &[u8] = b"gpui-user-vault-item-hkdf-v1";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RefreshableCredential {
    pub credential_id: String,
    pub provider_scope: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub version: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl std::fmt::Debug for RefreshableCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshableCredential")
            .field("credential_id", &self.credential_id)
            .field("provider_scope", &self.provider_scope)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[REDACTED]"))
            .field("expires_at_ms", &self.expires_at_ms)
            .field("version", &self.version)
            .finish()
    }
}

impl RefreshableCredential {
    pub fn is_stale(&self, now_ms: i64, lead_time_ms: i64) -> bool {
        if self.access_token.trim().is_empty() {
            return true;
        }
        match self.expires_at_ms {
            Some(exp) => exp.saturating_sub(now_ms) <= lead_time_ms,
            None => false,
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RefreshedTokens {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl std::fmt::Debug for RefreshedTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshedTokens")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[REDACTED]"))
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefreshOutcome {
    /// Credential was already fresh before acquiring the refresh lock.
    Fresh(RefreshableCredential),
    /// Another worker refreshed the credential while we waited for the lock.
    AlreadyRefreshed(RefreshableCredential),
    /// Concurrent caller holding a just-rotated refresh token reused the 60s retention cache.
    ReusedRotated(RefreshableCredential),
    /// Upstream refresh succeeded and was committed.
    Refreshed(RefreshableCredential),
    /// Underlying credential changed while the upstream refresh HTTP call was in flight;
    /// our refresh result was discarded and the newer stored credential was returned.
    ChangedMeanwhile(RefreshableCredential),
}

impl RefreshOutcome {
    pub fn credential(&self) -> &RefreshableCredential {
        match self {
            Self::Fresh(c)
            | Self::AlreadyRefreshed(c)
            | Self::ReusedRotated(c)
            | Self::Refreshed(c)
            | Self::ChangedMeanwhile(c) => c,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    #[error("credential '{0}' not found")]
    NotFound(String),
    #[error("lock file I/O error: {0}")]
    LockIo(String),
    #[error("timed out waiting {timeout_ms}ms for refresh lock on '{credential_id}'")]
    LockTimeout {
        credential_id: String,
        timeout_ms: u64,
    },
    #[error("upstream refresh failed: {0}")]
    Upstream(String),
    #[error("failed persisting refreshed credential: {0}")]
    Storage(String),
}

struct CachedRotation {
    tokens: RefreshedTokens,
    retain_until_ms: i64,
}

/// 60-second retention cache for single-use rotating refresh tokens (GitLab, OpenAI, OpenCode).
/// Keyed by `"{provider_scope}\0{old_refresh_token}"` so concurrent callers holding a just-rotated
/// refresh token reuse the newly minted tokens instead of triggering `invalid_grant`.
/// Failures are NEVER cached and immediately evict any stale entry for that key.
#[derive(Clone, Default)]
pub struct RotatingRefreshCache {
    entries: Arc<Mutex<HashMap<String, CachedRotation>>>,
    retention_ms: i64,
}

impl RotatingRefreshCache {
    pub fn new(retention_ms: i64) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            retention_ms: retention_ms.max(1_000),
        }
    }

    pub fn make_key(provider_scope: &str, old_refresh_token: &str) -> String {
        format!("{provider_scope}\0{old_refresh_token}")
    }

    pub fn get(
        &self,
        provider_scope: &str,
        old_refresh_token: &str,
        now_ms: i64,
    ) -> Option<RefreshedTokens> {
        let key = Self::make_key(provider_scope, old_refresh_token);
        let mut guard = self.entries.lock();
        if let Some(entry) = guard.get(&key)
            && now_ms < entry.retain_until_ms
        {
            return Some(entry.tokens.clone());
        }
        guard.remove(&key);
        None
    }

    pub fn insert(
        &self,
        provider_scope: &str,
        old_refresh_token: &str,
        tokens: RefreshedTokens,
        now_ms: i64,
    ) {
        let key = Self::make_key(provider_scope, old_refresh_token);
        self.entries.lock().insert(
            key,
            CachedRotation {
                tokens,
                retain_until_ms: now_ms.saturating_add(self.retention_ms),
            },
        );
    }

    pub fn evict(&self, provider_scope: &str, old_refresh_token: &str) {
        let key = Self::make_key(provider_scope, old_refresh_token);
        self.entries.lock().remove(&key);
    }

    pub fn prune(&self, now_ms: i64) -> usize {
        let mut guard = self.entries.lock();
        let before = guard.len();
        guard.retain(|_, v| now_ms < v.retain_until_ms);
        before.saturating_sub(guard.len())
    }
}

struct AdvisoryFileLockGuard {
    file: File,
}

impl Drop for AdvisoryFileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn sanitize_lock_component(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn acquire_advisory_lock_blocking(
    lock_path: PathBuf,
    credential_id: String,
    timeout_ms: u64,
) -> Result<AdvisoryFileLockGuard, RefreshError> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| RefreshError::LockIo(format!("create lock dir: {e}")))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| RefreshError::LockIo(format!("open lock file: {e}")))?;
    opencode_core::enforce_owner_only_0600(&lock_path)
        .map_err(|e| RefreshError::LockIo(format!("chmod 0600 lock file: {e}")))?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(10));
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(AdvisoryFileLockGuard { file }),
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                return Err(RefreshError::LockTimeout {
                    credential_id,
                    timeout_ms,
                });
            }
        }
    }
}

/// Coordinates OAuth credential refresh across both concurrent in-process tasks and
/// independent OS processes via per-credential `tokio::sync::Mutex` + `fs2` exclusive
/// file lock (`0600`), double-checked stale reads, `changed_meanwhile` optimistic-version
/// protection, and a 60-second rotating-refresh retention cache.
#[derive(Clone)]
pub struct CredentialRefreshCoordinator {
    lock_dir: PathBuf,
    lead_time_ms: i64,
    lock_timeout_ms: u64,
    in_flight: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    rotating_cache: Arc<RotatingRefreshCache>,
}

impl CredentialRefreshCoordinator {
    pub fn new(lock_dir: impl Into<PathBuf>) -> Self {
        Self {
            lock_dir: lock_dir.into(),
            lead_time_ms: REFRESH_EXPIRY_LEAD_MS,
            lock_timeout_ms: REFRESH_LOCK_TIMEOUT_MS,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            rotating_cache: Arc::new(RotatingRefreshCache::new(ROTATING_RETENTION_MS)),
        }
    }

    pub fn with_lead_time_ms(mut self, lead_time_ms: i64) -> Self {
        self.lead_time_ms = lead_time_ms.max(0);
        self
    }

    pub fn with_lock_timeout_ms(mut self, lock_timeout_ms: u64) -> Self {
        self.lock_timeout_ms = lock_timeout_ms.max(10);
        self
    }

    pub fn rotating_cache(&self) -> &RotatingRefreshCache {
        &self.rotating_cache
    }

    pub fn lock_dir(&self) -> &Path {
        &self.lock_dir
    }

    pub fn lock_file_path(&self, credential_id: &str) -> PathBuf {
        self.lock_dir.join(format!(
            "credential-refresh-{}.lock",
            sanitize_lock_component(credential_id)
        ))
    }

    fn credential_mutex(&self, credential_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.in_flight.lock();
        map.entry(credential_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Runs a coordinated refresh for `credential_id`:
    /// 1. Fast-path stale check via `read_current`.
    /// 2. Acquires in-process per-credential single-flight mutex + cross-process OS `fs2`
    ///    exclusive lock (`0600`) bounded by `lock_timeout_ms`.
    /// 3. Double-checks `read_current` under lock; returns `AlreadyRefreshed` if fresh.
    /// 4. Checks 60-second `RotatingRefreshCache` for `(provider_scope, refresh_token)`.
    /// 5. Executes `do_refresh(&snapshot)`; on error evicts cache entry & returns error.
    /// 6. Re-reads `read_current` right before committing (`changed_meanwhile` guard):
    ///    if `version` or `refresh_token` changed concurrently, discards our result and
    ///    returns `RefreshOutcome::ChangedMeanwhile(latest)`.
    /// 7. Commits new tokens via `commit_updated` and caches rotated token for 60s.
    pub async fn refresh_if_stale<ReadFn, RefreshFn, RefreshFut, CommitFn>(
        &self,
        credential_id: &str,
        now_ms: i64,
        mut read_current: ReadFn,
        mut do_refresh: RefreshFn,
        mut commit_updated: CommitFn,
    ) -> Result<RefreshOutcome, RefreshError>
    where
        ReadFn: FnMut() -> Result<Option<RefreshableCredential>, RefreshError>,
        RefreshFn: FnMut(RefreshableCredential) -> RefreshFut,
        RefreshFut: Future<Output = Result<RefreshedTokens, RefreshError>>,
        CommitFn: FnMut(RefreshedTokens) -> Result<RefreshableCredential, RefreshError>,
    {
        let initial = read_current()?
            .ok_or_else(|| RefreshError::NotFound(credential_id.to_string()))?;
        if !initial.is_stale(now_ms, self.lead_time_ms) {
            return Ok(RefreshOutcome::Fresh(initial));
        }

        struct InFlightEvict<'a> {
            map: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
            key: String,
            gate: Arc<tokio::sync::Mutex<()>>,
        }
        impl Drop for InFlightEvict<'_> {
            fn drop(&mut self) {
                let mut guard = self.map.lock();
                if guard
                    .get(&self.key)
                    .is_some_and(|arc| Arc::ptr_eq(arc, &self.gate) && Arc::strong_count(arc) == 2)
                {
                    guard.remove(&self.key);
                }
            }
        }
        let _in_flight_evict = InFlightEvict {
            map: &self.in_flight,
            key: credential_id.to_string(),
            gate: self.credential_mutex(credential_id),
        };
        let _in_proc_guard = _in_flight_evict.gate.lock().await;

        let lock_path = self.lock_file_path(credential_id);
        let cid_owned = credential_id.to_string();
        let timeout_ms = self.lock_timeout_ms;
        let _os_lock_guard = tokio::task::spawn_blocking(move || {
            acquire_advisory_lock_blocking(lock_path, cid_owned, timeout_ms)
        })
        .await
        .map_err(|e| RefreshError::LockIo(format!("lock task join error: {e}")))??;

        // Double-checked stale read after acquiring both locks
        let snapshot = read_current()?
            .ok_or_else(|| RefreshError::NotFound(credential_id.to_string()))?;
        if !snapshot.is_stale(now_ms, self.lead_time_ms) || snapshot.version > initial.version {
            return Ok(RefreshOutcome::AlreadyRefreshed(snapshot));
        }

        // Check 60s rotating-refresh retention cache
        if let Some(ref old_rt) = snapshot.refresh_token
            && let Some(cached_tokens) =
                self.rotating_cache
                    .get(&snapshot.provider_scope, old_rt, now_ms)
        {
            let updated = commit_updated(cached_tokens)?;
            return Ok(RefreshOutcome::ReusedRotated(updated));
        }

        // Perform upstream token refresh
        let refreshed = match do_refresh(snapshot.clone()).await {
            Ok(tokens) => tokens,
            Err(err) => {
                if let Some(ref old_rt) = snapshot.refresh_token {
                    self.rotating_cache.evict(&snapshot.provider_scope, old_rt);
                }
                return Err(err);
            }
        };

        // changed_meanwhile guard: verify stored row was not mutated while HTTP call ran
        let before_commit = read_current()?
            .ok_or_else(|| RefreshError::NotFound(credential_id.to_string()))?;
        if before_commit.version != snapshot.version
            || before_commit.refresh_token != snapshot.refresh_token
        {
            return Ok(RefreshOutcome::ChangedMeanwhile(before_commit));
        }

        if let Some(ref old_rt) = snapshot.refresh_token {
            self.rotating_cache.insert(
                &snapshot.provider_scope,
                old_rt,
                refreshed.clone(),
                now_ms,
            );
        }

        let committed = commit_updated(refreshed)?;
        Ok(RefreshOutcome::Refreshed(committed))
    }
}

/// Encrypted envelope interoperable with `routes/user_vault.rs` & `bot-browser/src/e2ee_sync.rs`
/// under category `"ai_oauth"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiOauthVaultEnvelope {
    pub category: String,
    pub item_key: String,
    pub revision: i64,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub deleted: bool,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VaultCryptoError {
    #[error("invalid ai_oauth vault item_key '{0}': {1}")]
    InvalidItemKey(String, String),
    #[error("invalid vault category '{0}': expected 'ai_oauth'")]
    InvalidCategory(String),
    #[error("vault cryptographic error: {0}")]
    Crypto(String),
}

pub fn validate_ai_oauth_item_key(item_key: &str) -> Result<(), VaultCryptoError> {
    if item_key.is_empty() || item_key.len() > 128 {
        return Err(VaultCryptoError::InvalidItemKey(
            item_key.to_string(),
            "must be 1..=128 characters".to_string(),
        ));
    }
    if item_key.contains("..") {
        return Err(VaultCryptoError::InvalidItemKey(
            item_key.to_string(),
            "cannot contain '..'".to_string(),
        ));
    }
    if !item_key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(VaultCryptoError::InvalidItemKey(
            item_key.to_string(),
            "only ASCII alphanumeric and '-', '_', '.', ':' are allowed".to_string(),
        ));
    }
    Ok(())
}

fn derive_ai_oauth_subkey(
    root_key: &[u8; 32],
    user_id: u64,
    item_key: &str,
) -> Result<Zeroizing<[u8; 32]>, VaultCryptoError> {
    let hk = Hkdf::<Sha256>::new(Some(USER_VAULT_ITEM_HKDF_SALT), root_key);
    let info = format!(
        "gpui-user-vault:subkey:v1|{user_id}|{USER_VAULT_CATEGORY_AI_OAUTH}|{item_key}"
    );
    let mut subkey = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *subkey)
        .map_err(|e| VaultCryptoError::Crypto(format!("HKDF-SHA256 expand failed: {e}")))?;
    Ok(subkey)
}

fn build_ai_oauth_aad(user_id: u64, item_key: &str, revision: i64) -> String {
    format!(
        "gpui-user-vault:item:v1|{user_id}|{USER_VAULT_CATEGORY_AI_OAUTH}|{item_key}|{revision}"
    )
}

/// Seals `plaintext` into an E2EE `user_vault` (`category = "ai_oauth"`) envelope using
/// exact HKDF-SHA256 subkey derivation, 12-byte CSPRNG nonce, ChaCha20-Poly1305 AEAD,
/// and exact AAD binding (`user_id`, `category`, `item_key`, `revision`).
pub fn seal_ai_oauth_vault_envelope(
    root_key: &[u8; 32],
    user_id: u64,
    item_key: &str,
    revision: i64,
    plaintext: &[u8],
) -> Result<AiOauthVaultEnvelope, VaultCryptoError> {
    validate_ai_oauth_item_key(item_key)?;
    let subkey = derive_ai_oauth_subkey(root_key, user_id, item_key)?;
    let aad = build_ai_oauth_aad(user_id, item_key, revision);

    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| VaultCryptoError::Crypto(format!("nonce entropy failed: {e}")))?;

    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*subkey));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| VaultCryptoError::Crypto(format!("ChaCha20-Poly1305 encrypt failed: {e}")))?;

    Ok(AiOauthVaultEnvelope {
        category: USER_VAULT_CATEGORY_AI_OAUTH.to_string(),
        item_key: item_key.to_string(),
        revision,
        nonce_b64: B64_STD.encode(nonce_bytes),
        ciphertext_b64: B64_STD.encode(ciphertext),
        deleted: false,
        updated_at_ms: Utc::now().timestamp_millis(),
    })
}

/// Opens and authenticates an E2EE `user_vault` (`category = "ai_oauth"`) envelope.
pub fn open_ai_oauth_vault_envelope(
    root_key: &[u8; 32],
    user_id: u64,
    envelope: &AiOauthVaultEnvelope,
) -> Result<Zeroizing<Vec<u8>>, VaultCryptoError> {
    if envelope.category != USER_VAULT_CATEGORY_AI_OAUTH {
        return Err(VaultCryptoError::InvalidCategory(envelope.category.clone()));
    }
    validate_ai_oauth_item_key(&envelope.item_key)?;

    let nonce_bytes = B64_STD
        .decode(envelope.nonce_b64.trim())
        .map_err(|e| VaultCryptoError::Crypto(format!("invalid nonce base64: {e}")))?;
    if nonce_bytes.len() != 12 {
        return Err(VaultCryptoError::Crypto(format!(
            "invalid nonce length: {} bytes (expected 12)",
            nonce_bytes.len()
        )));
    }
    let ciphertext = B64_STD
        .decode(envelope.ciphertext_b64.trim())
        .map_err(|e| VaultCryptoError::Crypto(format!("invalid ciphertext base64: {e}")))?;

    let subkey = derive_ai_oauth_subkey(root_key, user_id, &envelope.item_key)?;
    let aad = build_ai_oauth_aad(user_id, &envelope.item_key, envelope.revision);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*subkey));
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| {
            VaultCryptoError::Crypto(
                "AEAD authentication failed (wrong key, user_id, item_key, revision, or tampered ciphertext)".to_string(),
            )
        })?;

    Ok(Zeroizing::new(plaintext))
}
