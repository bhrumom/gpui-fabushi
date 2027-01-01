#![forbid(unsafe_code)]

//! Stage 1 Vault Security Tiering, Envelope v2 (`tier` / `zk` / `schema_v`),
//! Forward-Compatible Category Classifier, and Dual-Factor / Recovery v2 `UserVaultCrypto` APIs.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use chrono::Utc;
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::e2ee_sync::{
    AccountSyncWrapKey, Argon2KdfParams, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    USER_VAULT_KDF_ALG_ARGON2ID, USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2,
    USER_VAULT_KDF_ALG_SPLIT_KEY_V2, UnlockedUserVaultKey, UserVaultCategory, UserVaultCrypto,
    UserVaultKeyEnvelope,
};
use crate::types::{BotBrowserError, CredentialMeta};

pub use crate::vault_security_custody::*;

/// Envelope schema version 1 (legacy pre-tiering envelope).
pub const USER_VAULT_ENVELOPE_SCHEMA_V1: u32 = 1;
/// Envelope schema version 2 (Stage 1 tiered envelope with `tier`, `zk`, `schema_v`,
/// `device_key_id`, `recovery_generation`, and `recovery_used`).
pub const USER_VAULT_ENVELOPE_SCHEMA_V2: u32 = 2;

/// Stage 1 dual-factor KDF identifier: requires BOTH user passphrase (Argon2id) AND
/// local `VaultDeviceKey` wrapped serially around the 256-bit Vault Master Key (VMK).
pub const USER_VAULT_KDF_ALG_DUAL_FACTOR_V2: &str = "dual_factor_v2";

/// OS Keyring service dedicated to local-only `VaultDeviceKey` material (never synced).
pub const VAULT_DEVICE_KEY_KEYRING_SERVICE: &str = "com.fabushi.vault-device-key";

/// Default idle auto-lock timeout (15 minutes).
pub const DEFAULT_VAULT_IDLE_TIMEOUT_MS: i64 = 15 * 60 * 1000;

/// Security isolation tier of a vault asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VaultAssetTier {
    /// Passwords, TOTP seeds, payment cards, environment secrets, recovery material.
    /// Strictly requires zero-knowledge encryption (`zk = true`) when synced; forbidden with `account_key_v1`.
    #[default]
    Tier0,
    /// Active browser sessions, cookies, managed account metadata, OAuth tokens.
    Tier1,
    /// Contact/address autofill profiles, bookmarks, browsing history, preferences.
    Tier2,
}

impl VaultAssetTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0 => "tier0",
            Self::Tier1 => "tier1",
            Self::Tier2 => "tier2",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, BotBrowserError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tier0" | "tier-0" | "tier_0" | "0" => Ok(Self::Tier0),
            "tier1" | "tier-1" | "tier_1" | "1" => Ok(Self::Tier1),
            "tier2" | "tier-2" | "tier_2" | "2" => Ok(Self::Tier2),
            other => Err(BotBrowserError::Storage(format!(
                "invalid vault asset tier `{other}` (expected tier0, tier1, or tier2)"
            ))),
        }
    }

    /// Returns `true` when cloud storage strictly requires zero-knowledge client key custody.
    pub const fn requires_zero_knowledge(self) -> bool {
        matches!(self, Self::Tier0)
    }
}

/// Synchronization policy attached to each vault asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VaultSyncPolicy {
    /// Never leaves the current device (e.g. device-bound secrets or split TOTP).
    LocalOnly,
    /// Synced to cloud ONLY when the active envelope is zero-knowledge (`zk = true`, never `account_key_v1`).
    #[default]
    CloudZkOnly,
    /// Allowed to sync under standard account sync (`Tier1` / `Tier2` only; illegal for `Tier0`).
    CloudAllowed,
}

impl VaultSyncPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalOnly => "local_only",
            Self::CloudZkOnly => "cloud_zk_only",
            Self::CloudAllowed => "cloud_allowed",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, BotBrowserError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local_only" | "local" => Ok(Self::LocalOnly),
            "cloud_zk_only" | "zk_only" => Ok(Self::CloudZkOnly),
            "cloud_allowed" | "cloud" => Ok(Self::CloudAllowed),
            other => Err(BotBrowserError::Storage(format!(
                "invalid vault sync_policy `{other}`"
            ))),
        }
    }

    /// Enforces tier-to-sync-policy invariants (`Tier0` can NEVER use `CloudAllowed`).
    pub fn validate_for_tier(self, tier: VaultAssetTier) -> Result<(), BotBrowserError> {
        if tier == VaultAssetTier::Tier0 && self == Self::CloudAllowed {
            return Err(BotBrowserError::PermissionDenied(
                "Tier-0 vault asset cannot use sync_policy=cloud_allowed (must be local_only or cloud_zk_only)"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Custody mode of a credential's TOTP second factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TotpCustodyPolicy {
    /// No TOTP secret configured on this credential.
    #[default]
    None,
    /// TOTP seed stored in the same vault as the password (surfaces TOTP co-custody risk hint).
    CoLocated,
    /// TOTP seed pinned strictly to local device storage (never synced to cloud with password).
    DeviceOnly,
    /// 2FA managed in an external hardware key or mobile authenticator outside Fabushi Vault.
    ExternalAuthenticator,
}

impl TotpCustodyPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CoLocated => "co_located",
            Self::DeviceOnly => "device_only",
            Self::ExternalAuthenticator => "external_authenticator",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, BotBrowserError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "" => Ok(Self::None),
            "co_located" | "colocated" | "same_vault" => Ok(Self::CoLocated),
            "device_only" | "split_device_only" => Ok(Self::DeviceOnly),
            "external_authenticator" | "external_only" | "external" => {
                Ok(Self::ExternalAuthenticator)
            }
            other => Err(BotBrowserError::Storage(format!(
                "invalid totp_custody `{other}`"
            ))),
        }
    }

    /// Returns `true` when password and TOTP seed reside in the same synced vault (`CoLocated`).
    pub const fn has_co_custody_risk(self) -> bool {
        matches!(self, Self::CoLocated)
    }
}

/// UI / audit badge indicating whether an asset is protected under Zero-Knowledge custody
/// or still rests under legacy `account_key_v1` non-ZK custody awaiting migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultCustodyBadge {
    /// Dual-factor serial wrapping (`dual_factor_v2`: Argon2id Passphrase + local Device Key).
    ZeroKnowledgeDualFactor,
    /// Zero-knowledge single-factor or device-keychain custody (`argon2id`, `split_key_v2`, `device_keychain_v2`).
    ZeroKnowledgePassphrase,
    /// Strictly local-only asset (`sync_policy = local_only`).
    LocalDeviceOnly,
    /// Legacy `account_key_v1` server-derived wrap key (non-zero-knowledge; displays warning badge).
    NonZeroKnowledgeLegacy,
}

impl VaultCustodyBadge {
    pub const fn is_zero_knowledge(self) -> bool {
        !matches!(self, Self::NonZeroKnowledgeLegacy)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZeroKnowledgeDualFactor => "zk_dual_factor",
            Self::ZeroKnowledgePassphrase => "zk_passphrase",
            Self::LocalDeviceOnly => "local_device_only",
            Self::NonZeroKnowledgeLegacy => "non_zk_account_key_v1",
        }
    }

    pub const fn zh_label(self) -> &'static str {
        match self {
            Self::ZeroKnowledgeDualFactor => "零知识 · 双因子保护",
            Self::ZeroKnowledgePassphrase => "零知识加密",
            Self::LocalDeviceOnly => "仅本机存储",
            Self::NonZeroKnowledgeLegacy => "非零知识 (待迁移)",
        }
    }

    pub fn from_classification(
        sync_policy: VaultSyncPolicy,
        custody_kdf_alg: Option<&str>,
    ) -> Self {
        if sync_policy == VaultSyncPolicy::LocalOnly {
            return Self::LocalDeviceOnly;
        }
        match custody_kdf_alg.map(str::trim) {
            Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1) => Self::NonZeroKnowledgeLegacy,
            Some(USER_VAULT_KDF_ALG_DUAL_FACTOR_V2) => Self::ZeroKnowledgeDualFactor,
            _ => Self::ZeroKnowledgePassphrase,
        }
    }
}

/// Complete Stage 1 security classification stored alongside every vault asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAssetClassification {
    pub tier: VaultAssetTier,
    pub sync_policy: VaultSyncPolicy,
    pub totp_custody: TotpCustodyPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custody_kdf_alg: Option<String>,
}

impl Default for VaultAssetClassification {
    fn default() -> Self {
        Self {
            tier: VaultAssetTier::Tier0,
            sync_policy: VaultSyncPolicy::CloudZkOnly,
            totp_custody: TotpCustodyPolicy::None,
            custody_kdf_alg: None,
        }
    }
}

impl VaultAssetClassification {
    pub fn default_for_credential(has_totp: bool) -> Self {
        Self {
            tier: VaultAssetTier::Tier0,
            sync_policy: VaultSyncPolicy::CloudZkOnly,
            totp_custody: if has_totp {
                TotpCustodyPolicy::CoLocated
            } else {
                TotpCustodyPolicy::None
            },
            custody_kdf_alg: None,
        }
    }

    pub fn validate(&self) -> Result<(), BotBrowserError> {
        self.sync_policy.validate_for_tier(self.tier)
    }

    pub fn custody_badge(&self) -> VaultCustodyBadge {
        VaultCustodyBadge::from_classification(self.sync_policy, self.custody_kdf_alg.as_deref())
    }

    pub fn is_non_zk_legacy(&self) -> bool {
        self.custody_badge() == VaultCustodyBadge::NonZeroKnowledgeLegacy
    }
}

/// Enriched secret-free credential metadata pairing [`CredentialMeta`] with Stage 1 security classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialSecurityRecord {
    pub meta: CredentialMeta,
    pub classification: VaultAssetClassification,
    pub badge: VaultCustodyBadge,
    pub updated_at_ms: i64,
}

const USER_VAULT_KEY_VERSION_V2: u32 = 2;
const USER_VAULT_ITEM_V2_HKDF_SALT: &[u8] = b"gpui-user-vault-item-hkdf-v1";

fn default_envelope_schema_v1() -> u32 {
    USER_VAULT_ENVELOPE_SCHEMA_V1
}

fn default_recovery_generation_v1() -> u32 {
    1
}

/// Envelope v2 extended sync category set (superset of [`UserVaultCategory`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultSyncCategoryV2 {
    Password,
    BrowserCookie,
    AiOauth,
    BrowserHistory,
    BrowserBookmarks,
    BrowserTabs,
    BrowserSettings,
    FingerprintProfile,
    VaultLogin,
    VaultPayment,
    VaultContact,
    VaultEnvSecret,
    VaultManagedAccount,
}

impl From<UserVaultCategory> for VaultSyncCategoryV2 {
    fn from(value: UserVaultCategory) -> Self {
        match value {
            UserVaultCategory::Password => Self::Password,
            UserVaultCategory::BrowserCookie => Self::BrowserCookie,
            UserVaultCategory::AiOauth => Self::AiOauth,
            UserVaultCategory::BrowserHistory => Self::BrowserHistory,
            UserVaultCategory::BrowserBookmarks => Self::BrowserBookmarks,
            UserVaultCategory::BrowserTabs => Self::BrowserTabs,
            UserVaultCategory::BrowserSettings => Self::BrowserSettings,
            UserVaultCategory::FingerprintProfile => Self::FingerprintProfile,
        }
    }
}

impl UserVaultCategory {
    pub fn default_tier(&self) -> VaultAssetTier {
        VaultSyncCategoryV2::from(*self).default_tier()
    }
}

impl VaultSyncCategoryV2 {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::BrowserCookie => "browser_cookie",
            Self::AiOauth => "ai_oauth",
            Self::BrowserHistory => "browser_history",
            Self::BrowserBookmarks => "browser_bookmarks",
            Self::BrowserTabs => "browser_tabs",
            Self::BrowserSettings => "browser_settings",
            Self::FingerprintProfile => "fingerprint_profile",
            Self::VaultLogin => "vault_login",
            Self::VaultPayment => "vault_payment",
            Self::VaultContact => "vault_contact",
            Self::VaultEnvSecret => "vault_env_secret",
            Self::VaultManagedAccount => "vault_managed_account",
        }
    }

    pub fn default_tier(&self) -> VaultAssetTier {
        match self {
            Self::Password
            | Self::AiOauth
            | Self::VaultLogin
            | Self::VaultPayment
            | Self::VaultEnvSecret => VaultAssetTier::Tier0,
            Self::BrowserCookie | Self::FingerprintProfile | Self::VaultManagedAccount => {
                VaultAssetTier::Tier1
            }
            Self::VaultContact
            | Self::BrowserHistory
            | Self::BrowserBookmarks
            | Self::BrowserTabs
            | Self::BrowserSettings => VaultAssetTier::Tier2,
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(raw: &str) -> Result<Self, BotBrowserError> {
        match raw.trim() {
            "password" => Ok(Self::Password),
            "browser_cookie" => Ok(Self::BrowserCookie),
            "ai_oauth" => Ok(Self::AiOauth),
            "browser_history" => Ok(Self::BrowserHistory),
            "browser_bookmarks" => Ok(Self::BrowserBookmarks),
            "browser_tabs" => Ok(Self::BrowserTabs),
            "browser_settings" => Ok(Self::BrowserSettings),
            "fingerprint_profile" => Ok(Self::FingerprintProfile),
            "vault_login" => Ok(Self::VaultLogin),
            "vault_payment" => Ok(Self::VaultPayment),
            "vault_contact" => Ok(Self::VaultContact),
            "vault_env_secret" => Ok(Self::VaultEnvSecret),
            "vault_managed_account" => Ok(Self::VaultManagedAccount),
            other => Err(BotBrowserError::Storage(format!(
                "unknown vault v2 category `{other}`"
            ))),
        }
    }
}

impl std::str::FromStr for VaultSyncCategoryV2 {
    type Err = BotBrowserError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str(s)
    }
}

/// Stage 1 Envelope v2 wire & storage representation carrying `schema_v`, `tier`, `zk`,
/// `device_key_id`, `recovery_generation`, and `recovery_used` while flattening [`UserVaultKeyEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultKeyEnvelopeV2 {
    #[serde(flatten)]
    pub base: UserVaultKeyEnvelope,
    #[serde(default = "default_envelope_schema_v1")]
    pub schema_v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zk: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_key_id: Option<String>,
    #[serde(default = "default_recovery_generation_v1")]
    pub recovery_generation: u32,
    #[serde(default)]
    pub recovery_used: bool,
}

impl std::ops::Deref for UserVaultKeyEnvelopeV2 {
    type Target = UserVaultKeyEnvelope;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl From<UserVaultKeyEnvelope> for UserVaultKeyEnvelopeV2 {
    fn from(base: UserVaultKeyEnvelope) -> Self {
        let is_zk = is_zero_knowledge_kdf_alg(&base.kdf_alg);
        Self {
            base,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V1,
            tier: None,
            zk: Some(is_zk),
            device_key_id: None,
            recovery_generation: 1,
            recovery_used: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedVaultBlobV2 {
    pub category: VaultSyncCategoryV2,
    pub schema_v: u32,
    pub tier: VaultAssetTier,
    pub zk: bool,
    pub item_key: String,
    pub revision: i64,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub deleted: bool,
    pub updated_at_ms: i64,
}

fn validate_v2_item_key(item_key: &str) -> Result<(), BotBrowserError> {
    let trimmed = item_key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.chars().any(|c| c.is_control() || c == '|')
    {
        return Err(BotBrowserError::Storage(format!(
            "invalid vault v2 item_key `{item_key}`"
        )));
    }
    Ok(())
}

fn derive_v2_item_subkey(
    root_key: &[u8; 32],
    user_id: u64,
    category: VaultSyncCategoryV2,
    item_key: &str,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    let hk = Hkdf::<Sha256>::new(Some(USER_VAULT_ITEM_V2_HKDF_SALT), root_key);
    let info = format!(
        "gpui-user-vault:subkey:v1|{user_id}|{}|{item_key}",
        category.as_str()
    );
    let mut subkey = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *subkey)
        .map_err(|e| BotBrowserError::Crypto(format!("vault v2 item HKDF failed: {e}")))?;
    Ok(subkey)
}

fn build_v2_item_aad(
    user_id: u64,
    category: VaultSyncCategoryV2,
    tier: VaultAssetTier,
    item_key: &str,
    revision: i64,
) -> String {
    format!(
        "fabushi-user-vault:item:v2|{user_id}|{}|{}|{item_key}|{revision}",
        tier.as_str(),
        category.as_str()
    )
}

impl UnlockedUserVaultKey {
    /// Seals an Envelope v2 vault item under HKDF-SHA256 + ChaCha20-Poly1305 binding
    /// `tier`, `category`, `item_key`, and `revision` into AEAD AAD.
    pub fn seal_item_v2(
        &self,
        user_id: u64,
        category: VaultSyncCategoryV2,
        tier: VaultAssetTier,
        item_key: &str,
        revision: i64,
        plaintext: &[u8],
    ) -> Result<EncryptedVaultBlobV2, BotBrowserError> {
        validate_v2_item_key(item_key)?;
        let subkey = derive_v2_item_subkey(self.as_bytes(), user_id, category, item_key)?;
        let aad = build_v2_item_aad(user_id, category, tier, item_key, revision);
        let mut nonce_bytes = [0u8; 12];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| BotBrowserError::Crypto(format!("vault v2 item nonce entropy: {e}")))?;
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*subkey));
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|e| BotBrowserError::Crypto(format!("vault v2 item encrypt failed: {e}")))?;
        Ok(EncryptedVaultBlobV2 {
            category,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier,
            zk: true,
            item_key: item_key.to_string(),
            revision,
            nonce_b64: BASE64_STANDARD.encode(nonce_bytes),
            ciphertext_b64: BASE64_STANDARD.encode(ciphertext),
            deleted: false,
            updated_at_ms: Utc::now().timestamp_millis(),
        })
    }

    /// Opens an [`EncryptedVaultBlobV2`] verifying its Envelope v2 tier-bound AEAD AAD.
    pub fn open_item_v2(
        &self,
        user_id: u64,
        blob: &EncryptedVaultBlobV2,
    ) -> Result<Zeroizing<Vec<u8>>, BotBrowserError> {
        validate_v2_item_key(&blob.item_key)?;
        let nonce_bytes = BASE64_STANDARD
            .decode(blob.nonce_b64.trim())
            .map_err(|e| BotBrowserError::Crypto(format!("invalid v2 nonce base64: {e}")))?;
        if nonce_bytes.len() != 12 {
            return Err(BotBrowserError::Crypto(format!(
                "invalid v2 nonce length: {} bytes",
                nonce_bytes.len()
            )));
        }
        let ciphertext = BASE64_STANDARD
            .decode(blob.ciphertext_b64.trim())
            .map_err(|e| BotBrowserError::Crypto(format!("invalid v2 ct base64: {e}")))?;
        let subkey =
            derive_v2_item_subkey(self.as_bytes(), user_id, blob.category, &blob.item_key)?;
        let aad = build_v2_item_aad(
            user_id,
            blob.category,
            blob.tier,
            &blob.item_key,
            blob.revision,
        );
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
                BotBrowserError::Crypto(
                    "vault v2 item AEAD authentication failed (wrong key, user, tier, category, item_key, or revision)"
                        .to_string(),
                )
            })?;
        Ok(Zeroizing::new(plaintext))
    }
}

fn parse_v2_recovery_key_raw(raw_key: &str) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    let trimmed = raw_key.trim();
    let stripped = trimmed
        .strip_prefix("EK-")
        .or_else(|| trimmed.strip_prefix("ek-"))
        .unwrap_or(trimmed);
    let normalized = Zeroizing::new(
        stripped
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect::<String>(),
    );
    let decoded = Zeroizing::new(
        BASE32_NOPAD
            .decode(normalized.as_bytes())
            .map_err(|e| BotBrowserError::Crypto(format!("invalid recovery key Base32: {e}")))?,
    );
    if decoded.len() != 32 {
        return Err(BotBrowserError::Crypto(format!(
            "invalid recovery key byte length: {} (expected 32)",
            decoded.len()
        )));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&decoded);
    Ok(out)
}

impl UserVaultCrypto {
    /// Initializes a Stage 1 Envelope v2 Zero-Knowledge Tier-0 vault using dual-factor serial
    /// wrapping (`dual_factor_v2`: Passphrase Argon2id + local [`VaultDeviceKey`], both required).
    pub fn initialize_with_dual_factor(
        user_id: u64,
        passphrase: &str,
        device_key: &VaultDeviceKey,
        params: Argon2KdfParams,
    ) -> Result<(UnlockedUserVaultKey, UserVaultKeyEnvelopeV2, Zeroizing<String>), BotBrowserError> {
        if passphrase.is_empty() {
            return Err(BotBrowserError::Crypto(
                "vault passphrase cannot be empty for dual-factor vault".to_string(),
            ));
        }
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|e| {
            BotBrowserError::Crypto(format!("failed generating dual-factor salt entropy: {e}"))
        })?;
        let mut root_key = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *root_key).map_err(|e| {
            BotBrowserError::Crypto(format!("failed generating dual-factor VMK entropy: {e}"))
        })?;

        let wrapped_root_key_b64 =
            seal_vmk_dual_factor(user_id, &root_key, passphrase, &salt, params, device_key)?;
        let (recovery_wrapped, recovery_key) = seal_recovery_vmk_v2(user_id, 1, &root_key)?;

        let envelope = UserVaultKeyEnvelopeV2 {
            base: UserVaultKeyEnvelope {
                key_version: USER_VAULT_KEY_VERSION_V2,
                kdf_alg: USER_VAULT_KDF_ALG_DUAL_FACTOR_V2.to_string(),
                kdf_salt_b64: BASE64_STANDARD.encode(salt),
                kdf_params: params,
                wrapped_root_key_b64,
                recovery_wrapped_root_key_b64: Some(recovery_wrapped),
                updated_at_ms: Utc::now().timestamp_millis(),
            },
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier: Some(VaultAssetTier::Tier0.as_str().to_string()),
            zk: Some(true),
            device_key_id: Some(device_key.key_id().to_string()),
            recovery_generation: 1,
            recovery_used: false,
        };

        Ok((
            UnlockedUserVaultKey::from_bytes(*root_key),
            envelope,
            recovery_key,
        ))
    }

    /// Unlocks a Stage 1 `dual_factor_v2` envelope requiring BOTH `passphrase` AND `device_key`.
    pub fn unlock_with_dual_factor(
        user_id: u64,
        passphrase: &str,
        device_key: &VaultDeviceKey,
        envelope: &UserVaultKeyEnvelopeV2,
    ) -> Result<UnlockedUserVaultKey, BotBrowserError> {
        if envelope.kdf_alg.trim() != USER_VAULT_KDF_ALG_DUAL_FACTOR_V2 {
            return Err(BotBrowserError::Crypto(format!(
                "unsupported envelope kdf_alg `{}` for dual-factor unlock",
                envelope.kdf_alg
            )));
        }
        let salt = BASE64_STANDARD
            .decode(envelope.kdf_salt_b64.trim())
            .map_err(|e| BotBrowserError::Crypto(format!("invalid kdf_salt_b64: {e}")))?;
        let root_key = open_vmk_dual_factor(
            user_id,
            &envelope.wrapped_root_key_b64,
            passphrase,
            &salt,
            envelope.kdf_params,
            device_key,
            envelope.device_key_id.as_deref(),
        )?;
        Ok(UnlockedUserVaultKey::from_bytes(*root_key))
    }

    /// Unlocks an Envelope v2 recovery key enforcing `recovery_used == false` and `recovery_generation`.
    pub fn unlock_with_recovery_key_v2(
        user_id: u64,
        recovery_key: &str,
        envelope: &UserVaultKeyEnvelopeV2,
    ) -> Result<UnlockedUserVaultKey, BotBrowserError> {
        if envelope.recovery_used {
            return Err(BotBrowserError::PermissionDenied(format!(
                "recovery code for generation {} has already been used",
                envelope.recovery_generation.max(1)
            )));
        }
        let wrapped_b64 = envelope
            .recovery_wrapped_root_key_b64
            .as_deref()
            .ok_or_else(|| {
                BotBrowserError::Crypto(
                    "vault key envelope does not contain a recovery-wrapped root key".to_string(),
                )
            })?;
        let recovery_raw = parse_v2_recovery_key_raw(recovery_key)?;
        if envelope.schema_v >= USER_VAULT_ENVELOPE_SCHEMA_V2
            || envelope.kdf_alg.trim() == USER_VAULT_KDF_ALG_DUAL_FACTOR_V2
            || envelope.recovery_generation > 1
        {
            if let Ok(root_key) = open_recovery_vmk_v2(
                user_id,
                envelope.recovery_generation.max(1),
                &recovery_raw,
                wrapped_b64,
            ) {
                return Ok(UnlockedUserVaultKey::from_bytes(*root_key));
            }
        }
        Self::unlock_with_recovery_key(user_id, recovery_key, &envelope.base)
    }

    /// Consumes a one-time recovery key for the current `recovery_generation`, marking
    /// `recovery_used = true` and clearing `recovery_wrapped_root_key_b64` so it cannot be replayed.
    pub fn consume_recovery_key(
        user_id: u64,
        recovery_key: &str,
        envelope: &UserVaultKeyEnvelopeV2,
    ) -> Result<(UnlockedUserVaultKey, UserVaultKeyEnvelopeV2), BotBrowserError> {
        let unlocked = Self::unlock_with_recovery_key_v2(user_id, recovery_key, envelope)?;
        let mut updated = envelope.clone();
        updated.recovery_used = true;
        updated.base.recovery_wrapped_root_key_b64 = None;
        updated.recovery_generation = updated.recovery_generation.max(1);
        updated.schema_v = updated.schema_v.max(USER_VAULT_ENVELOPE_SCHEMA_V2);
        updated.base.updated_at_ms = Utc::now().timestamp_millis();
        Ok((unlocked, updated))
    }

    /// Issues a brand-new recovery code at `recovery_generation + 1` with `recovery_used = false`,
    /// binding the incremented generation into HKDF + AEAD AAD so prior generations never replay.
    pub fn rotate_recovery_key(
        user_id: u64,
        existing: &UnlockedUserVaultKey,
        envelope: &UserVaultKeyEnvelopeV2,
    ) -> Result<(UserVaultKeyEnvelopeV2, Zeroizing<String>), BotBrowserError> {
        let next_gen = envelope
            .recovery_generation
            .max(1)
            .checked_add(1)
            .ok_or_else(|| BotBrowserError::Crypto("recovery_generation overflow".to_string()))?;
        let (wrapped, formatted) = seal_recovery_vmk_v2(user_id, next_gen, existing.as_bytes())?;
        let mut updated = envelope.clone();
        updated.schema_v = updated.schema_v.max(USER_VAULT_ENVELOPE_SCHEMA_V2);
        updated.recovery_generation = next_gen;
        updated.recovery_used = false;
        updated.base.recovery_wrapped_root_key_b64 = Some(wrapped);
        updated.base.updated_at_ms = Utc::now().timestamp_millis();
        Ok((updated, formatted))
    }

    /// Stage 1 Envelope v2 downgrade guard: strictly refuses downgrading a `tier0`, `zk = true`,
    /// or `dual_factor_v2` vault envelope to non-zero-knowledge `account_key_v1`.
    pub fn rewrap_root_key_with_account_key_v2(
        user_id: u64,
        existing: &UnlockedUserVaultKey,
        envelope: &UserVaultKeyEnvelopeV2,
        account_wrap_key: &AccountSyncWrapKey,
    ) -> Result<UserVaultKeyEnvelopeV2, BotBrowserError> {
        if envelope.kdf_alg.trim() == USER_VAULT_KDF_ALG_DUAL_FACTOR_V2
            || envelope.schema_v >= USER_VAULT_ENVELOPE_SCHEMA_V2
            || envelope.zk == Some(true)
            || envelope
                .tier
                .as_deref()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("tier0"))
        {
            return Err(BotBrowserError::PermissionDenied(
                "cannot downgrade Tier-0 or Envelope v2 zero-knowledge vault to account_key_v1"
                    .to_string(),
            ));
        }
        let rewrapped = Self::rewrap_root_key_with_account_key(
            user_id,
            existing,
            &envelope.base,
            account_wrap_key,
        )?;
        Ok(UserVaultKeyEnvelopeV2 {
            base: rewrapped,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V1,
            tier: envelope.tier.clone(),
            zk: Some(false),
            device_key_id: None,
            recovery_generation: envelope.recovery_generation.max(1),
            recovery_used: envelope.recovery_used,
        })
    }
}

/// Forward-compatible classifier for pulled cloud vault item categories.
///
/// Ensures older or subset clients skip unknown future/v2 categories cleanly without aborting
/// the sync loop, overwriting unknown items, or issuing deletion tombstones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PulledVaultCategory {
    Known(UserVaultCategory),
    Unknown(String),
}

impl PulledVaultCategory {
    pub fn classify(raw_category: &str) -> Self {
        let trimmed = raw_category.trim();
        match UserVaultCategory::from_str(trimmed) {
            Ok(cat) => Self::Known(cat),
            Err(_) => Self::Unknown(trimmed.to_string()),
        }
    }
}

/// Forward-compatible classifier for Stage 1/2 Envelope v2 sync clients (skips future v3+ unknown categories).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PulledVaultCategoryV2 {
    Known(VaultSyncCategoryV2),
    Unknown(String),
}

impl PulledVaultCategoryV2 {
    pub fn classify(raw_category: &str) -> Self {
        let trimmed = raw_category.trim();
        match VaultSyncCategoryV2::from_str(trimmed) {
            Ok(cat) => Self::Known(cat),
            Err(_) => Self::Unknown(trimmed.to_string()),
        }
    }
}

/// Raw wire item summary used to verify old-client forward compatibility with Envelope v2 items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPulledVaultItem {
    pub category: String,
    pub item_key: String,
    pub revision: i64,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub deleted: bool,
    pub updated_at_ms: i64,
    #[serde(default = "default_raw_item_schema_v1")]
    pub schema_v: u32,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub zk: Option<bool>,
}

fn default_raw_item_schema_v1() -> u32 {
    USER_VAULT_ENVELOPE_SCHEMA_V1
}

/// Result of filtering pulled Envelope v2 wire items for a legacy v1 sync consumer:
/// unknown categories are skipped cleanly (never overwritten, never deleted) while advancing `latest_revision`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyCompatPullFilterResult {
    pub latest_revision: i64,
    pub accepted_v1_items: Vec<RawPulledVaultItem>,
    pub skipped_unknown_categories: Vec<String>,
}

pub fn filter_pulled_items_for_legacy_v1_client(
    since_revision: i64,
    server_latest_revision: i64,
    items: Vec<RawPulledVaultItem>,
) -> LegacyCompatPullFilterResult {
    let mut latest_revision = server_latest_revision.max(since_revision);
    let mut accepted_v1_items = Vec::new();
    let mut skipped_unknown_categories = Vec::new();
    for item in items {
        latest_revision = latest_revision.max(item.revision);
        match PulledVaultCategory::classify(&item.category) {
            PulledVaultCategory::Known(_) => accepted_v1_items.push(item),
            PulledVaultCategory::Unknown(unknown_cat) => {
                skipped_unknown_categories.push(unknown_cat);
            }
        }
    }
    LegacyCompatPullFilterResult {
        latest_revision,
        accepted_v1_items,
        skipped_unknown_categories,
    }
}

/// Returns `true` when `kdf_alg` provides client-only Zero-Knowledge key custody (server cannot unwrap VMK).
pub fn is_zero_knowledge_kdf_alg(kdf_alg: &str) -> bool {
    matches!(
        kdf_alg.trim(),
        USER_VAULT_KDF_ALG_DUAL_FACTOR_V2
            | USER_VAULT_KDF_ALG_SPLIT_KEY_V2
            | USER_VAULT_KDF_ALG_ARGON2ID
            | USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2
    )
}
