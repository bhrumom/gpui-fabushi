//! Per-user isolated AI Provider Router registry with AEAD encryption at rest.
//!
//! Each authenticated user owns an independent `ProviderRouter` instance stored
//! under `"user_providers_state"` / `<user_id>` in `HermesStateStore`.
//!
//! Security guarantees:
//! 1. **Strict tenant isolation**: User A's synced Vertex AI ADC, Codex OAuth,
//!    custom API keys, routing groups, masking rules, and active model selection
//!    are NEVER visible or callable by User B.
//! 2. **Authenticated encryption at rest**: Persisted `ProviderRouterState`
//!    blobs are encrypted with `ChaCha20Poly1305` using a per-user 256-bit key
//!    derived via `HKDF-SHA256(master_key, salt, user_id)` and bound with
//!    associated data (`AAD = "user_providers_state:<user_id>"`) so ciphertexts
//!    cannot be decrypted or swapped across users.
//! 3. **Safe platform default seeding**: New users start from a clean router
//!    seeded ONLY with non-subscription platform defaults (e.g. `local_hermes`
//!    and operator-configured `.env` providers, never another user's private
//!    subscriptions or synced OAuth credentials).
//! 4. **Seamless cross-device reuse**: Logging in as the same `user_id` from
//!    any device (macOS, Windows, mobile, or after a server restart) reloads
//!    the user's encrypted router state and rehydrates live `VertexTokenManager`
//!    and `CodexTokenManager` instances automatically.

use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};

use super::providers::{ProviderConfig, ProviderRouter, ProviderRouterState};
use super::state_db::HermesStateStore;

const KV_NAMESPACE: &str = "user_providers_state";
const ENVELOPE_PREFIX: &str = "enc:v1:";
const HKDF_SALT: &[u8] = b"fabushi-user-provider-vault-v1";
const VAULT_KEY_FILENAME: &str = "provider_vault.key";

/// Thread-safe, per-user isolated `ProviderRouter` registry backed by encrypted
/// `HermesStateStore` KV persistence.
pub struct UserProviderRegistry {
    store: HermesStateStore,
    master_key: [u8; 32],
    routers: RwLock<HashMap<String, ProviderRouter>>,
}

impl UserProviderRegistry {
    /// Creates a new registry backed by `store`.
    ///
    /// Key resolution order:
    /// 1. `FABUSHI_PROVIDER_MASTER_KEY` env var (hashed via SHA-256 to 32 bytes).
    /// 2. `<data_dir>/provider_vault.key` (created atomically with `0o600` + `sync_all` on first boot).
    /// 3. Ephemeral 256-bit CSPRNG key when `data_dir` is `None` (`:memory:` / test stores).
    pub fn new(store: HermesStateStore, data_dir: Option<&Path>) -> Self {
        let master_key = match resolve_or_create_master_key(data_dir) {
            Ok(key) => key,
            Err(err) => {
                tracing::error!(
                    data_dir = ?data_dir,
                    error = %err,
                    "Failed to load/persist provider vault master key; falling back to CSPRNG ephemeral key (persisted user vaults will not decrypt across restarts)"
                );
                generate_csprng_key_or_panic()
            }
        };
        Self {
            store,
            master_key,
            routers: RwLock::new(HashMap::new()),
        }
    }

    /// Fail-fast constructor that returns `Err` instead of degrading to an ephemeral key when
    /// `data_dir` is configured but the vault key file is corrupt or unwritable.
    pub fn try_new(store: HermesStateStore, data_dir: Option<&Path>) -> Result<Self, String> {
        let master_key = resolve_or_create_master_key(data_dir)?;
        Ok(Self {
            store,
            master_key,
            routers: RwLock::new(HashMap::new()),
        })
    }

    /// Normalizes a user ID key; returns `None` for blank/whitespace strings.
    pub fn normalize_user_id(user_id: &str) -> Option<String> {
        let trimmed = user_id.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Returns the isolated `ProviderRouter` for `user_id`, loading and
    /// decrypting persisted state from SQLite on first access, or seeding a
    /// clean router from `platform_base`'s non-subscription defaults.
    pub fn get_or_load(&self, user_id: &str, platform_base: &ProviderRouter) -> ProviderRouter {
        let Some(uid) = Self::normalize_user_id(user_id) else {
            return platform_base.clone();
        };

        if let Ok(guard) = self.routers.read() {
            if let Some(existing) = guard.get(&uid) {
                return existing.clone();
            }
        }

        let loaded = self.load_or_seed_router(&uid, platform_base);
        let mut guard = self.routers.write().unwrap_or_else(|e| e.into_inner());
        guard.entry(uid).or_insert(loaded).clone()
    }

    /// Persists the current state of `user_id`'s `ProviderRouter` (including
    /// `synced_vertex_adcs` and `synced_codex_oauths`) encrypted at rest into
    /// SQLite.
    pub fn persist(&self, user_id: &str) -> Result<(), String> {
        let Some(uid) = Self::normalize_user_id(user_id) else {
            return Ok(());
        };
        let router = {
            let guard = self.routers.read().unwrap_or_else(|e| e.into_inner());
            guard.get(&uid).cloned()
        };
        let Some(router) = router else {
            return Ok(());
        };
        let snap = router.snapshot();
        let plaintext = serde_json::to_vec(&snap)
            .map_err(|e| format!("Failed to serialize user provider state: {e}"))?;
        let sealed = self.seal_for_user(&uid, &plaintext)?;
        self.store
            .kv_set(KV_NAMESPACE, &uid, &sealed)
            .map_err(|e| format!("Failed to persist encrypted user provider state: {e}"))
    }

    /// Evicts `user_id`'s cached router and clears its persisted vault entry.
    pub fn reset_user(&self, user_id: &str) {
        let Some(uid) = Self::normalize_user_id(user_id) else {
            return;
        };
        {
            let mut guard = self.routers.write().unwrap_or_else(|e| e.into_inner());
            guard.remove(&uid);
        }
        if let Err(err) = self.store.kv_delete(KV_NAMESPACE, &uid) {
            tracing::warn!(
                user_id = %uid,
                error = %err,
                "Failed to delete persisted user provider vault entry during reset_user"
            );
        }
    }

    fn load_or_seed_router(&self, uid: &str, platform_base: &ProviderRouter) -> ProviderRouter {
        let router = seed_from_platform_base(platform_base);
        if let Ok(Some(raw)) = self.store.kv_get(KV_NAMESPACE, uid) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                match self.open_for_user(uid, trimmed) {
                    Ok(bytes) => match serde_json::from_slice::<ProviderRouterState>(&bytes) {
                        Ok(mut saved) => {
                            let pruned = if platform_base.is_multi_tenant_server_mode() {
                                prune_unconsented_cloud_codex_oauth_state(&mut saved)
                            } else {
                                false
                            };
                            router.sync_from_state(&saved);
                            if pruned {
                                router.reconcile_active_provider();
                                tracing::info!(
                                    user_id = %uid,
                                    "Pruned legacy unconsented Codex/ChatGPT OAuth provider state on multi-tenant load"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                user_id = %uid,
                                error = %e,
                                "Corrupt deserialized user provider state; starting from clean platform base"
                            );
                        }
                    },
                    Err(e) => {
                        tracing::warn!(
                            user_id = %uid,
                            error = %e,
                            "Failed to decrypt user provider state; starting from clean platform base"
                        );
                    }
                }
            }
        }
        router
    }

    fn derive_user_key(&self, uid: &str) -> [u8; 32] {
        let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), &self.master_key);
        let mut okm = [0u8; 32];
        hk.expand(format!("user:{uid}").as_bytes(), &mut okm)
            .expect("32-byte HKDF output is always valid");
        okm
    }

    pub fn seal_for_user(&self, uid: &str, plaintext: &[u8]) -> Result<String, String> {
        let user_key = self.derive_user_key(uid);
        let cipher = ChaCha20Poly1305::new_from_slice(&user_key)
            .map_err(|e| format!("cipher init failed: {e}"))?;
        let mut nonce_bytes = [0u8; 12];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| format!("CSPRNG failure generating nonce: {e}"))?;
        let aad = format!("{KV_NAMESPACE}:{uid}");
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|e| format!("AEAD encryption failed: {e}"))?;
        let mut combined = Vec::with_capacity(12 + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);
        let encoded = base64::engine::general_purpose::STANDARD.encode(combined);
        Ok(format!("{ENVELOPE_PREFIX}{encoded}"))
    }

    pub fn open_for_user(&self, uid: &str, sealed: &str) -> Result<Vec<u8>, String> {
        let payload_b64 = sealed
            .strip_prefix(ENVELOPE_PREFIX)
            .ok_or_else(|| "Unsupported user provider vault envelope format".to_string())?;
        let combined = base64::engine::general_purpose::STANDARD
            .decode(payload_b64)
            .map_err(|e| format!("Invalid base64 in user provider vault: {e}"))?;
        if combined.len() < 12 + 16 {
            return Err("Truncated AEAD ciphertext in user provider vault".to_string());
        }
        let (nonce_bytes, ciphertext) = combined.split_at(12);
        let user_key = self.derive_user_key(uid);
        let cipher = ChaCha20Poly1305::new_from_slice(&user_key)
            .map_err(|e| format!("cipher init failed: {e}"))?;
        let aad = format!("{KV_NAMESPACE}:{uid}");
        cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                "AEAD authentication failed (wrong key or tampered user vault)".to_string()
            })
    }
}

/// Seeds a fresh per-user `ProviderRouter` using ONLY non-subscription platform
/// defaults from `platform_base`. Never copies any user's synced OAuth tokens
/// (`synced_vertex_adcs`, `synced_codex_oauths`) or local subscriptions.
fn seed_from_platform_base(platform_base: &ProviderRouter) -> ProviderRouter {
    let base_snap = platform_base.snapshot();
    let router = ProviderRouter::new();
    router.set_multi_tenant_server_mode(platform_base.is_multi_tenant_server_mode());
    router.set_allow_local_fallback(base_snap.allow_local_fallback);
    router.set_routing_strategy(base_snap.routing_strategy);

    // Copy only non-subscription platform providers (e.g., operator env keys or test mocks).
    for cfg in base_snap.providers.values() {
        if cfg.id == "local_hermes" || cfg.is_subscription {
            continue;
        }
        let clean: ProviderConfig = cfg.clone();
        router.register_provider(clean);
    }

    // Preserve active platform default if it is a non-subscription provider.
    if !base_snap.active_provider_id.is_empty()
        && base_snap.active_provider_id != "local_hermes"
        && base_snap
            .providers
            .get(&base_snap.active_provider_id)
            .is_some_and(|p| !p.is_subscription && p.enabled)
    {
        let model_opt =
            (!base_snap.active_model.trim().is_empty()).then_some(base_snap.active_model.as_str());
        let _ = router.set_active(&base_snap.active_provider_id, model_opt);
    }

    router
}

fn generate_csprng_key() -> Result<[u8; 32], String> {
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key)
        .map_err(|e| format!("OS CSPRNG failure generating 256-bit provider vault key: {e}"))?;
    Ok(key)
}

fn generate_csprng_key_or_panic() -> [u8; 32] {
    generate_csprng_key().expect("OS CSPRNG unavailable for provider vault key")
}

fn resolve_or_create_master_key(data_dir: Option<&Path>) -> Result<[u8; 32], String> {
    if let Ok(env_secret) = std::env::var("FABUSHI_PROVIDER_MASTER_KEY") {
        let trimmed = env_secret.trim();
        if !trimmed.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(b"fabushi-provider-master-key-env-v1:");
            hasher.update(trimmed.as_bytes());
            return Ok(hasher.finalize().into());
        }
    }

    if let Some(dir) = data_dir {
        let key_path = dir.join(VAULT_KEY_FILENAME);
        if key_path.exists() {
            let raw = std::fs::read_to_string(&key_path).map_err(|e| {
                format!(
                    "Refusing to overwrite unreadable provider vault key '{}': {e}",
                    key_path.display()
                )
            })?;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .map_err(|e| {
                    format!(
                        "Refusing to overwrite corrupt base64 provider vault key '{}': {e}",
                        key_path.display()
                    )
                })?;
            if decoded.len() != 32 {
                return Err(format!(
                    "Refusing to overwrite invalid-length provider vault key '{}' (got {} bytes, expected 32)",
                    key_path.display(),
                    decoded.len()
                ));
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            return Ok(key);
        }

        let key = generate_csprng_key()?;
        std::fs::create_dir_all(dir).map_err(|e| {
            format!(
                "Failed to create provider vault directory '{}': {e}",
                dir.display()
            )
        })?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(key);
        write_secret_file_atomic(&key_path, &encoded).map_err(|e| {
            format!(
                "Failed to atomically persist provider vault key '{}': {e}",
                key_path.display()
            )
        })?;
        return Ok(key);
    }

    generate_csprng_key()
}

fn write_secret_file_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(
        ".{}.{}.tmp",
        VAULT_KEY_FILENAME,
        uuid::Uuid::new_v4().simple()
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn provider_has_explicit_cloud_oauth_opt_in(cfg: &ProviderConfig) -> bool {
    cfg.cloud_oauth_opted_in
}

fn is_personal_codex_or_chatgpt_oauth_provider(cfg: &ProviderConfig) -> bool {
    if cfg.api_mode == super::providers::ApiMode::CodexResponses {
        return true;
    }
    let base_l = cfg.base_url.trim().to_ascii_lowercase();
    if base_l.contains("chatgpt.com/backend-api/codex") {
        return true;
    }
    let id_l = cfg.id.trim().to_ascii_lowercase();
    if id_l == "codex_oauth"
        || id_l.starts_with("codex:")
        || id_l.starts_with("codex_acct:")
        || id_l.starts_with("magpie_codex:")
    {
        return true;
    }
    cfg.is_subscription && matches!(id_l.as_str(), "chatgpt" | "openai")
}

/// Prunes legacy unconsented personal Codex / ChatGPT OAuth providers and `synced_codex_oauths`
/// from a persisted `ProviderRouterState` loaded on a multi-tenant cloud server.
///
/// Preserves:
/// - All non-OAuth / static API-key providers (`is_subscription == false` and non-`CodexResponses`).
/// - Platform / first-party providers (`fabushi`, `local_hermes`, etc.).
/// - Personal OAuth providers explicitly marked with `cloud_oauth_opted_in: true`.
pub fn prune_unconsented_cloud_codex_oauth_state(state: &mut ProviderRouterState) -> bool {
    let mut opted_in_ids = std::collections::HashSet::new();
    let mut removed_ids = std::collections::HashSet::new();
    for (id, cfg) in &state.providers {
        if is_personal_codex_or_chatgpt_oauth_provider(cfg) {
            if provider_has_explicit_cloud_oauth_opt_in(cfg) {
                opted_in_ids.insert(id.clone());
            } else {
                removed_ids.insert(id.clone());
            }
        }
    }

    let mut changed = !removed_ids.is_empty();
    if !removed_ids.is_empty() {
        state.providers.retain(|id, _| !removed_ids.contains(id));
        state
            .provider_health
            .retain(|id, _| !removed_ids.contains(id));
        state
            .fallback_chain
            .retain(|t| !removed_ids.contains(&t.provider_id));
        state
            .model_profiles
            .retain(|_, p| !removed_ids.contains(&p.provider_id));
    }

    let before_oauths = state.synced_codex_oauths.len();
    state
        .synced_codex_oauths
        .retain(|id, _| opted_in_ids.contains(id));
    if state.synced_codex_oauths.len() != before_oauths {
        changed = true;
    }

    let before_subs = state.subscriptions.len();
    state.subscriptions.retain(|sub| {
        if removed_ids.contains(&sub.id) {
            return false;
        }
        if sub.kind == fabushi_harness::gateway::SubscriptionKind::CodexChatGpt
            && !opted_in_ids.contains(&sub.id)
        {
            return false;
        }
        true
    });
    if state.subscriptions.len() != before_subs {
        changed = true;
    }

    if removed_ids.contains(&state.active_provider_id)
        || (!state.active_provider_id.is_empty()
            && state.active_provider_id != "local_hermes"
            && !state.providers.contains_key(&state.active_provider_id))
    {
        state.active_provider_id.clear();
        state.active_model.clear();
        changed = true;
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::providers::{ApiMode, CredentialPool};
    use fabushi_harness::gateway::{CodexOAuthCredentials, ProtocolKind, SubscriptionAccount, SubscriptionKind};

    #[test]
    fn test_try_new_refuses_to_overwrite_corrupt_vault_key_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let key_path = tmp.path().join(VAULT_KEY_FILENAME);
        std::fs::write(&key_path, "!!!corrupt-not-base64!!!").unwrap();

        let store = HermesStateStore::open_in_memory().unwrap();
        let err = UserProviderRegistry::try_new(store, Some(tmp.path()))
            .err()
            .expect("corrupt vault key must fail closed");
        assert!(err.contains("Refusing to overwrite corrupt"));
        // Original corrupt file must stay untouched (not silently clobbered).
        assert_eq!(
            std::fs::read_to_string(&key_path).unwrap(),
            "!!!corrupt-not-base64!!!"
        );
    }

    #[test]
    fn multi_tenant_load_prunes_legacy_unconsented_codex_oauth_but_keeps_api_keys_and_opt_in() {
        let store = HermesStateStore::open_in_memory().unwrap();
        let reg = UserProviderRegistry::new(store.clone(), None);

        let mut legacy = ProviderRouter::new().snapshot();
        legacy.active_provider_id = "codex:legacy@example.com".to_string();
        legacy.active_model = "gpt-5.4".to_string();

        // 1. Legacy unconsented CodexResponses provider + synced_codex_oauths
        legacy.providers.insert(
            "codex:legacy@example.com".to_string(),
            ProviderConfig {
                id: "codex:legacy@example.com".to_string(),
                name: "Codex Legacy".to_string(),
                api_mode: ApiMode::CodexResponses,
                base_url: "https://chatgpt.com/backend-api/codex".to_string(),
                default_model: "gpt-5.4".to_string(),
                credentials: CredentialPool::with_single_key("k1", "eyJ.legacy"),
                enabled: true,
                is_subscription: true,
                ..Default::default()
            },
        );
        legacy.synced_codex_oauths.insert(
            "codex:legacy@example.com".to_string(),
            CodexOAuthCredentials {
                refresh_token: "rt_legacy".to_string(),
                client_id: None,
                token_url: None,
            },
        );
        legacy.subscriptions.push(SubscriptionAccount {
            id: "codex:legacy@example.com".to_string(),
            kind: SubscriptionKind::CodexChatGpt,
            label: "Codex Legacy".to_string(),
            email: Some("legacy@example.com".to_string()),
            account_id: Some("acct_legacy".to_string()),
            plan: Some("plus".to_string()),
            active: true,
            base_url: Some("https://chatgpt.com/backend-api/codex".to_string()),
            protocol: ProtocolKind::CodexResponses,
            default_model: Some("gpt-5.4".to_string()),
            source_path: String::new(),
            expires_at_ms: None,
            access_token: None,
            headers: std::collections::BTreeMap::new(),
        });

        // 2. Unconsented canonical `chatgpt` OAuth integration provider
        legacy.providers.insert(
            "chatgpt".to_string(),
            ProviderConfig {
                id: "chatgpt".to_string(),
                name: "ChatGPT OAuth".to_string(),
                api_mode: ApiMode::ChatCompletions,
                base_url: "https://api.openai.com/v1".to_string(),
                default_model: "gpt-5.4".to_string(),
                credentials: CredentialPool::with_single_key("k2", "eyJ.unconsented"),
                enabled: true,
                is_subscription: true,
                ..Default::default()
            },
        );

        // 3. Static cloud API key provider (must survive!)
        legacy.providers.insert(
            "custom-openai-key".to_string(),
            ProviderConfig {
                id: "custom-openai-key".to_string(),
                name: "My OpenAI API Key".to_string(),
                api_mode: ApiMode::ChatCompletions,
                base_url: "https://api.openai.com/v1".to_string(),
                default_model: "gpt-5.4".to_string(),
                credentials: CredentialPool::with_single_key("k3", "sk-live-key"),
                enabled: true,
                is_subscription: false,
                ..Default::default()
            },
        );

        // 4. Explicitly opted-in cloud OAuth provider (must survive with zero internal HTTP header leak!)
        legacy.providers.insert(
            "codex:opted@example.com".to_string(),
            ProviderConfig {
                id: "codex:opted@example.com".to_string(),
                name: "Codex Opted In".to_string(),
                api_mode: ApiMode::CodexResponses,
                base_url: "https://chatgpt.com/backend-api/codex".to_string(),
                default_model: "gpt-5.4".to_string(),
                credentials: CredentialPool::with_single_key("k4", "eyJ.opted"),
                enabled: true,
                is_subscription: true,
                cloud_oauth_opted_in: true,
                ..Default::default()
            },
        );

        let sealed = reg
            .seal_for_user("42", &serde_json::to_vec(&legacy).unwrap())
            .expect("seal");
        store.kv_set(KV_NAMESPACE, "42", &sealed).unwrap();

        let platform_base = ProviderRouter::new();
        platform_base.set_multi_tenant_server_mode(true);
        let loaded = reg.get_or_load("42", &platform_base);
        let snap = loaded.snapshot();

        assert!(
            !snap.providers.contains_key("codex:legacy@example.com"),
            "unconsented CodexResponses provider must be pruned on multi-tenant load"
        );
        assert!(
            !snap.providers.contains_key("chatgpt"),
            "unconsented chatgpt OAuth provider must be pruned on multi-tenant load"
        );
        assert!(
            !snap.synced_codex_oauths.contains_key("codex:legacy@example.com"),
            "unconsented synced_codex_oauths must be pruned on multi-tenant load"
        );
        assert!(
            snap.subscriptions.is_empty(),
            "unconsented CodexChatGpt subscription must be pruned"
        );
        assert!(
            snap.providers.contains_key("custom-openai-key"),
            "static cloud API key provider must be preserved"
        );
        let opted = snap
            .providers
            .get("codex:opted@example.com")
            .expect("explicitly opted-in OAuth provider must be preserved");
        assert!(opted.cloud_oauth_opted_in);
        assert!(opted.headers.is_empty());
        assert_ne!(snap.active_provider_id, "codex:legacy@example.com");
    }
}
