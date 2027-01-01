#![forbid(unsafe_code)]

//! Stage 1 Vault Security Tiering, Dual-Factor Serial VMK Wrapping (`dual_factor_v2`),
//! Idle / Screen-Lock Auto-Lock Custodian, Monotonic Recovery Code Generation & Consumption,
//! Forward-Compatible Envelope v2 Category Classifier, and `account_key_v1` Legacy Non-ZK
//! Scanner & Zero-Knowledge Key-Rotation Migrator.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use argon2::{Algorithm, Argon2, Params as Argon2Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use chrono::Utc;
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::e2ee_sync::{
    AccountSyncWrapKey, Argon2KdfParams, EncryptedVaultBlob, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    USER_VAULT_KDF_ALG_ARGON2ID, USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2,
    USER_VAULT_KDF_ALG_SPLIT_KEY_V2, UnlockedUserVaultKey, UserVaultCategory, UserVaultCrypto,
    UserVaultKeyEnvelope,
};
use crate::types::{BotBrowserError, CredentialMeta};
use crate::vault::CredentialVault;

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

const DUAL_FACTOR_PASS_HKDF_SALT: &[u8] = b"fabushi-vault-dual-factor-pass-hkdf-v2";
const DUAL_FACTOR_DEVICE_HKDF_SALT: &[u8] = b"fabushi-vault-dual-factor-device-hkdf-v2";
const RECOVERY_V2_HKDF_SALT: &[u8] = b"fabushi-vault-recovery-hkdf-v2";
const DUAL_FACTOR_INNER_CT_LEN: usize = 12 + 32 + 16; // 60 bytes
const DUAL_FACTOR_OUTER_BLOB_LEN: usize = 12 + DUAL_FACTOR_INNER_CT_LEN + 16; // 88 bytes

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

/// Local-only 256-bit Device Key factor for `dual_factor_v2` serial VMK wrapping.
///
/// Never transmitted to the server (only `key_id` appears in `UserVaultKeyEnvelope` metadata).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultDeviceKey {
    #[zeroize(skip)]
    key_id: String,
    secret: [u8; 32],
}

impl fmt::Debug for VaultDeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultDeviceKey")
            .field("key_id", &self.key_id)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct StoredDeviceKeyFile {
    #[zeroize(skip)]
    key_id: String,
    secret_hex: String,
}

impl VaultDeviceKey {
    /// Generates a fresh 256-bit CSPRNG local Device Key and deterministic `dkey_<16hex>` identifier.
    pub fn generate() -> Result<Self, BotBrowserError> {
        let mut secret = [0u8; 32];
        getrandom::getrandom(&mut secret).map_err(|e| {
            BotBrowserError::Crypto(format!("failed generating VaultDeviceKey entropy: {e}"))
        })?;
        let key_id = derive_device_key_id(&secret);
        Ok(Self { key_id, secret })
    }

    pub fn from_bytes(key_id: impl Into<String>, secret: [u8; 32]) -> Result<Self, BotBrowserError> {
        let kid = key_id.into().trim().to_string();
        if kid.is_empty() || kid.len() > 128 || kid.contains('|') {
            return Err(BotBrowserError::Crypto(
                "invalid VaultDeviceKey key_id".to_string(),
            ));
        }
        if secret.iter().all(|&b| b == 0) {
            return Err(BotBrowserError::Crypto(
                "rejected all-zero VaultDeviceKey secret".to_string(),
            ));
        }
        Ok(Self {
            key_id: kid,
            secret,
        })
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.secret
    }

    /// Saves the local Device Key atomically with `0o600` permissions and `O_NOFOLLOW` symlink protection.
    pub fn save_to_file(&self, path: &Path) -> Result<(), BotBrowserError> {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                return Err(BotBrowserError::Keyring(format!(
                    "refusing to write VaultDeviceKey through symlink {}",
                    path.display()
                )));
            }
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                }
            }
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(".vault-device-key.{}.tmp", Uuid::new_v4()));
        let stored = StoredDeviceKeyFile {
            key_id: self.key_id.clone(),
            secret_hex: hex::encode(self.secret),
        };
        let encoded = Zeroizing::new(serde_json::to_vec(&stored).map_err(|e| {
            BotBrowserError::Crypto(format!("serialize VaultDeviceKey failed: {e}"))
        })?);

        let res: Result<(), BotBrowserError> = (|| {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut f = opts.open(&tmp_path)?;
            f.write_all(&encoded)?;
            f.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            drop(f);
            fs::rename(&tmp_path, path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Option<Self>, BotBrowserError> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(BotBrowserError::Io(e.to_string())),
        };
        if meta.file_type().is_symlink() {
            return Err(BotBrowserError::Keyring(format!(
                "refusing to load VaultDeviceKey from symlink {}",
                path.display()
            )));
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts.open(path)?;
        let mut raw = Zeroizing::new(Vec::new());
        file.take(2048).read_to_end(&mut raw)?;
        let parsed: StoredDeviceKeyFile = serde_json::from_slice(&raw).map_err(|e| {
            BotBrowserError::Keyring(format!("corrupt VaultDeviceKey file {}: {e}", path.display()))
        })?;
        let bytes = Zeroizing::new(hex::decode(parsed.secret_hex.trim()).map_err(|e| {
            BotBrowserError::Keyring(format!("corrupt VaultDeviceKey hex: {e}"))
        })?);
        if bytes.len() != 32 {
            return Err(BotBrowserError::Keyring(format!(
                "unexpected VaultDeviceKey byte length: {}",
                bytes.len()
            )));
        }
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&bytes);
        Self::from_bytes(parsed.key_id.clone(), secret).map(Some)
    }

    pub fn load_or_create_file(path: &Path) -> Result<Self, BotBrowserError> {
        if let Some(existing) = Self::load_from_file(path)? {
            return Ok(existing);
        }
        let fresh = Self::generate()?;
        fresh.save_to_file(path)?;
        Ok(fresh)
    }

    pub fn save_to_keyring(&self, scope_slug: &str) -> Result<(), BotBrowserError> {
        let account = format!("device-key-v2:{}", scope_slug.trim());
        let entry = keyring::Entry::new(VAULT_DEVICE_KEY_KEYRING_SERVICE, &account)
            .map_err(|e| BotBrowserError::Keyring(format!("open device-key keyring: {e}")))?;
        let payload = Zeroizing::new(format!("{}:{}", self.key_id, hex::encode(self.secret)));
        entry
            .set_password(&payload)
            .map_err(|e| BotBrowserError::Keyring(format!("store device-key keyring: {e}")))
    }

    pub fn load_from_keyring(scope_slug: &str) -> Result<Option<Self>, BotBrowserError> {
        let account = format!("device-key-v2:{}", scope_slug.trim());
        let entry = keyring::Entry::new(VAULT_DEVICE_KEY_KEYRING_SERVICE, &account)
            .map_err(|e| BotBrowserError::Keyring(format!("open device-key keyring: {e}")))?;
        match entry.get_password() {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                let Some((kid, hex_part)) = raw.trim().split_once(':') else {
                    return Err(BotBrowserError::Keyring(
                        "malformed VaultDeviceKey keyring entry".to_string(),
                    ));
                };
                let decoded = Zeroizing::new(hex::decode(hex_part.trim()).map_err(|e| {
                    BotBrowserError::Keyring(format!("corrupt VaultDeviceKey keyring hex: {e}"))
                })?);
                if decoded.len() != 32 {
                    return Err(BotBrowserError::Keyring(
                        "unexpected VaultDeviceKey keyring secret length".to_string(),
                    ));
                }
                let mut secret = [0u8; 32];
                secret.copy_from_slice(&decoded);
                Self::from_bytes(kid, secret).map(Some)
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(BotBrowserError::Keyring(format!(
                "read VaultDeviceKey from keyring: {e}"
            ))),
        }
    }
}

fn derive_device_key_id(secret: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi-vault:device-key-id:v2|");
    hasher.update(secret);
    let digest = hasher.finalize();
    format!("dkey_{}", hex::encode(&digest[..8]))
}

fn validate_argon2(params: Argon2KdfParams) -> Result<Argon2Params, BotBrowserError> {
    if params.m_cost_kib < 8 || params.m_cost_kib > 4 * 1024 * 1024 {
        return Err(BotBrowserError::Crypto(format!(
            "Argon2id m_cost_kib out of safe bounds: {}",
            params.m_cost_kib
        )));
    }
    if params.t_cost == 0 || params.p_cost == 0 {
        return Err(BotBrowserError::Crypto(
            "Argon2id t_cost and p_cost must be >= 1".to_string(),
        ));
    }
    Argon2Params::new(params.m_cost_kib, params.t_cost, params.p_cost, Some(32))
        .map_err(|e| BotBrowserError::Crypto(format!("invalid Argon2id params: {e}")))
}

fn derive_dual_factor_pass_kek(
    user_id: u64,
    device_key_id: &str,
    passphrase: &str,
    salt: &[u8],
    params: Argon2KdfParams,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    if passphrase.is_empty() {
        return Err(BotBrowserError::Crypto(
            "vault passphrase cannot be empty".to_string(),
        ));
    }
    if salt.len() < 16 {
        return Err(BotBrowserError::Crypto(format!(
            "dual-factor salt must be at least 16 bytes (got {})",
            salt.len()
        )));
    }
    let argon2_params = validate_argon2(params)?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params);
    let mut pass_master = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *pass_master)
        .map_err(|e| BotBrowserError::Crypto(format!("Argon2id derivation failed: {e}")))?;

    let hk = Hkdf::<Sha256>::new(Some(DUAL_FACTOR_PASS_HKDF_SALT), &*pass_master);
    let info = format!("fabushi-vault:dual-pass-kek:v2|{user_id}|{device_key_id}");
    let mut kek = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *kek)
        .map_err(|e| BotBrowserError::Crypto(format!("dual-factor pass HKDF failed: {e}")))?;
    Ok(kek)
}

fn derive_dual_factor_device_kek(
    user_id: u64,
    device_key: &VaultDeviceKey,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    let hk = Hkdf::<Sha256>::new(Some(DUAL_FACTOR_DEVICE_HKDF_SALT), device_key.secret_bytes());
    let info = format!(
        "fabushi-vault:dual-device-kek:v2|{user_id}|{}",
        device_key.key_id()
    );
    let mut kek = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *kek)
        .map_err(|e| BotBrowserError::Crypto(format!("dual-factor device HKDF failed: {e}")))?;
    Ok(kek)
}

/// Serially wraps a 256-bit VMK with Passphrase Argon2id KEK (inner ChaCha20-Poly1305)
/// followed by DeviceKey HKDF KEK (outer ChaCha20-Poly1305). Both factors are required to unwrap.
pub(crate) fn seal_vmk_dual_factor(
    user_id: u64,
    vmk: &[u8; 32],
    passphrase: &str,
    salt: &[u8],
    params: Argon2KdfParams,
    device_key: &VaultDeviceKey,
) -> Result<String, BotBrowserError> {
    let pass_kek =
        derive_dual_factor_pass_kek(user_id, device_key.key_id(), passphrase, salt, params)?;
    let dev_kek = derive_dual_factor_device_kek(user_id, device_key)?;

    let inner_aad = format!(
        "fabushi-vault:dual-factor-inner:v2|{user_id}|{}",
        device_key.key_id()
    );
    let mut inner_nonce = [0u8; 12];
    getrandom::getrandom(&mut inner_nonce).map_err(|e| {
        BotBrowserError::Crypto(format!("failed generating inner dual-factor nonce: {e}"))
    })?;
    let inner_cipher = ChaCha20Poly1305::new(Key::from_slice(&*pass_kek));
    let inner_ct = inner_cipher
        .encrypt(
            Nonce::from_slice(&inner_nonce),
            Payload {
                msg: vmk,
                aad: inner_aad.as_bytes(),
            },
        )
        .map_err(|e| BotBrowserError::Crypto(format!("inner dual-factor wrap failed: {e}")))?;
    let mut inner_combined = Zeroizing::new(Vec::with_capacity(DUAL_FACTOR_INNER_CT_LEN));
    inner_combined.extend_from_slice(&inner_nonce);
    inner_combined.extend_from_slice(&inner_ct);

    let outer_aad = format!(
        "fabushi-vault:dual-factor-outer:v2|{user_id}|{}",
        device_key.key_id()
    );
    let mut outer_nonce = [0u8; 12];
    getrandom::getrandom(&mut outer_nonce).map_err(|e| {
        BotBrowserError::Crypto(format!("failed generating outer dual-factor nonce: {e}"))
    })?;
    let outer_cipher = ChaCha20Poly1305::new(Key::from_slice(&*dev_kek));
    let outer_ct = outer_cipher
        .encrypt(
            Nonce::from_slice(&outer_nonce),
            Payload {
                msg: &inner_combined,
                aad: outer_aad.as_bytes(),
            },
        )
        .map_err(|e| BotBrowserError::Crypto(format!("outer dual-factor wrap failed: {e}")))?;

    let mut outer_combined = Zeroizing::new(Vec::with_capacity(DUAL_FACTOR_OUTER_BLOB_LEN));
    outer_combined.extend_from_slice(&outer_nonce);
    outer_combined.extend_from_slice(&outer_ct);
    Ok(BASE64_STANDARD.encode(&*outer_combined))
}

/// Peels the outer DeviceKey AEAD layer and then the inner Argon2id Passphrase AEAD layer to
/// recover the 256-bit VMK. Fails closed if either factor is missing, wrong, or mismatched.
pub(crate) fn open_vmk_dual_factor(
    user_id: u64,
    wrapped_b64: &str,
    passphrase: &str,
    salt: &[u8],
    params: Argon2KdfParams,
    device_key: &VaultDeviceKey,
    expected_device_key_id: Option<&str>,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    if passphrase.is_empty() {
        return Err(BotBrowserError::Crypto(
            "vault passphrase cannot be empty for dual-factor unlock".to_string(),
        ));
    }
    if let Some(expected_id) = expected_device_key_id.map(str::trim).filter(|s| !s.is_empty()) {
        if expected_id != device_key.key_id() {
            return Err(BotBrowserError::Crypto(format!(
                "VaultDeviceKey mismatch: envelope requires device_key_id `{expected_id}`, got `{}`",
                device_key.key_id()
            )));
        }
    }

    let outer_combined = BASE64_STANDARD
        .decode(wrapped_b64.trim())
        .map_err(|e| BotBrowserError::Crypto(format!("invalid dual-factor wrapped key base64: {e}")))?;
    if outer_combined.len() != DUAL_FACTOR_OUTER_BLOB_LEN {
        return Err(BotBrowserError::Crypto(format!(
            "unexpected dual-factor wrapped key length: {} bytes (expected {DUAL_FACTOR_OUTER_BLOB_LEN})",
            outer_combined.len()
        )));
    }

    let dev_kek = derive_dual_factor_device_kek(user_id, device_key)?;
    let outer_aad = format!(
        "fabushi-vault:dual-factor-outer:v2|{user_id}|{}",
        device_key.key_id()
    );
    let (outer_nonce, outer_ct) = outer_combined.split_at(12);
    let outer_cipher = ChaCha20Poly1305::new(Key::from_slice(&*dev_kek));
    let inner_combined = Zeroizing::new(
        outer_cipher
            .decrypt(
                Nonce::from_slice(outer_nonce),
                Payload {
                    msg: outer_ct,
                    aad: outer_aad.as_bytes(),
                },
            )
            .map_err(|_| {
                BotBrowserError::Crypto(
                    "dual-factor outer DeviceKey authentication failed".to_string(),
                )
            })?,
    );
    if inner_combined.len() != DUAL_FACTOR_INNER_CT_LEN {
        return Err(BotBrowserError::Crypto(
            "corrupt dual-factor inner ciphertext length".to_string(),
        ));
    }

    let pass_kek =
        derive_dual_factor_pass_kek(user_id, device_key.key_id(), passphrase, salt, params)?;
    let inner_aad = format!(
        "fabushi-vault:dual-factor-inner:v2|{user_id}|{}",
        device_key.key_id()
    );
    let (inner_nonce, inner_ct) = inner_combined.split_at(12);
    let inner_cipher = ChaCha20Poly1305::new(Key::from_slice(&*pass_kek));
    let vmk_vec = Zeroizing::new(
        inner_cipher
            .decrypt(
                Nonce::from_slice(inner_nonce),
                Payload {
                    msg: inner_ct,
                    aad: inner_aad.as_bytes(),
                },
            )
            .map_err(|_| {
                BotBrowserError::Crypto(
                    "dual-factor inner Passphrase authentication failed".to_string(),
                )
            })?,
    );
    if vmk_vec.len() != 32 {
        return Err(BotBrowserError::Crypto(
            "unwrapped dual-factor VMK has unexpected length".to_string(),
        ));
    }
    let mut vmk = Zeroizing::new([0u8; 32]);
    vmk.copy_from_slice(&vmk_vec);
    Ok(vmk)
}

pub(crate) fn build_recovery_aad_v2(user_id: u64, generation: u32) -> String {
    format!("fabushi-vault:recovery-root-key:v2|{user_id}|gen:{generation}")
}

pub(crate) fn derive_recovery_wrap_key_v2(
    user_id: u64,
    generation: u32,
    recovery_raw: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    let hk = Hkdf::<Sha256>::new(Some(RECOVERY_V2_HKDF_SALT), recovery_raw);
    let info = build_recovery_aad_v2(user_id, generation);
    let mut wrap_key = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *wrap_key)
        .map_err(|e| BotBrowserError::Crypto(format!("v2 recovery HKDF failed: {e}")))?;
    Ok(wrap_key)
}

pub(crate) fn seal_recovery_vmk_v2(
    user_id: u64,
    generation: u32,
    vmk: &[u8; 32],
) -> Result<(String, Zeroizing<String>), BotBrowserError> {
    if generation == 0 {
        return Err(BotBrowserError::Crypto(
            "recovery_generation must be >= 1".to_string(),
        ));
    }
    let mut recovery_raw = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *recovery_raw).map_err(|e| {
        BotBrowserError::Crypto(format!("failed generating v2 recovery entropy: {e}"))
    })?;
    let wrap_key = derive_recovery_wrap_key_v2(user_id, generation, &recovery_raw)?;
    let aad = build_recovery_aad_v2(user_id, generation);
    let mut nonce = [0u8; 12];
    getrandom::getrandom(&mut nonce).map_err(|e| {
        BotBrowserError::Crypto(format!("failed generating v2 recovery nonce: {e}"))
    })?;
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*wrap_key));
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: vmk,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|e| BotBrowserError::Crypto(format!("v2 recovery wrap failed: {e}")))?;
    let mut combined = Zeroizing::new(Vec::with_capacity(12 + ct.len()));
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&ct);

    let encoded = Zeroizing::new(BASE32_NOPAD.encode(&*recovery_raw));
    let mut formatted = Zeroizing::new(String::with_capacity(3 + encoded.len() + encoded.len() / 4));
    formatted.push_str("EK-");
    for (idx, ch) in encoded.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            formatted.push('-');
        }
        formatted.push(ch);
    }
    Ok((BASE64_STANDARD.encode(&*combined), formatted))
}

pub(crate) fn open_recovery_vmk_v2(
    user_id: u64,
    generation: u32,
    recovery_raw: &[u8; 32],
    wrapped_b64: &str,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError> {
    let combined = BASE64_STANDARD
        .decode(wrapped_b64.trim())
        .map_err(|e| BotBrowserError::Crypto(format!("invalid recovery wrapped base64: {e}")))?;
    if combined.len() != 12 + 32 + 16 {
        return Err(BotBrowserError::Crypto(format!(
            "unexpected recovery wrapped length: {} bytes",
            combined.len()
        )));
    }
    let wrap_key = derive_recovery_wrap_key_v2(user_id, generation, recovery_raw)?;
    let aad = build_recovery_aad_v2(user_id, generation);
    let (nonce, ct) = combined.split_at(12);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&*wrap_key));
    let pt = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                BotBrowserError::Crypto(
                    "v2 recovery key unwrap failed (wrong key, user, or generation)".to_string(),
                )
            })?,
    );
    let mut vmk = Zeroizing::new([0u8; 32]);
    vmk.copy_from_slice(&pt);
    Ok(vmk)
}

/// Reason why the in-memory vault session is currently locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultLockReason {
    InitialColdStart,
    ManualLock,
    IdleTimeout,
    ScreenLocked,
    KillSwitchRevoked,
}

struct VaultAutoLockInner {
    unlocked_key: Option<UnlockedUserVaultKey>,
    last_activity_ms: i64,
    lock_reason: Option<VaultLockReason>,
    idle_timeout_ms: i64,
    lock_on_screen_lock: bool,
    lock_epoch: u64,
}

/// Thread-safe in-memory VMK session custodian enforcing idle auto-lock, OS screen-lock
/// immediate lock, and emergency kill-switch wipe (`Zeroize` on drop of `UnlockedUserVaultKey`).
pub struct VaultAutoLockManager {
    inner: Mutex<VaultAutoLockInner>,
}

impl fmt::Debug for VaultAutoLockManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.lock();
        f.debug_struct("VaultAutoLockManager")
            .field("is_unlocked", &guard.unlocked_key.is_some())
            .field("lock_reason", &guard.lock_reason)
            .field("idle_timeout_ms", &guard.idle_timeout_ms)
            .field("lock_on_screen_lock", &guard.lock_on_screen_lock)
            .field("lock_epoch", &guard.lock_epoch)
            .finish()
    }
}

impl Default for VaultAutoLockManager {
    fn default() -> Self {
        Self::new(DEFAULT_VAULT_IDLE_TIMEOUT_MS, true)
    }
}

impl VaultAutoLockManager {
    pub fn new(idle_timeout_ms: i64, lock_on_screen_lock: bool) -> Self {
        Self {
            inner: Mutex::new(VaultAutoLockInner {
                unlocked_key: None,
                last_activity_ms: 0,
                lock_reason: Some(VaultLockReason::InitialColdStart),
                idle_timeout_ms: idle_timeout_ms.max(1_000),
                lock_on_screen_lock,
                lock_epoch: 0,
            }),
        }
    }

    pub fn set_policy(&self, idle_timeout_ms: i64, lock_on_screen_lock: bool) {
        let mut guard = self.inner.lock();
        guard.idle_timeout_ms = idle_timeout_ms.max(1_000);
        guard.lock_on_screen_lock = lock_on_screen_lock;
    }

    pub fn install_unlocked_key(&self, key: UnlockedUserVaultKey, now_ms: i64) -> u64 {
        let mut guard = self.inner.lock();
        guard.unlocked_key = Some(key);
        guard.last_activity_ms = now_ms;
        guard.lock_reason = None;
        guard.lock_epoch = guard.lock_epoch.wrapping_add(1);
        guard.lock_epoch
    }

    /// Evaluates idle timeout at `now_ms`, locking and zeroizing the VMK if expired.
    pub fn poll_idle_timeout(&self, now_ms: i64) -> bool {
        let mut guard = self.inner.lock();
        if guard.unlocked_key.is_some()
            && now_ms.saturating_sub(guard.last_activity_ms) >= guard.idle_timeout_ms
        {
            guard.unlocked_key = None;
            guard.lock_reason = Some(VaultLockReason::IdleTimeout);
            guard.lock_epoch = guard.lock_epoch.wrapping_add(1);
            return true;
        }
        false
    }

    /// Invoked on OS screen lock / sleep notification; immediately wipes the in-memory VMK.
    pub fn on_screen_locked(&self) -> bool {
        let mut guard = self.inner.lock();
        if guard.lock_on_screen_lock && guard.unlocked_key.is_some() {
            guard.unlocked_key = None;
            guard.lock_reason = Some(VaultLockReason::ScreenLocked);
            guard.lock_epoch = guard.lock_epoch.wrapping_add(1);
            return true;
        }
        false
    }

    /// Immediately wipes the in-memory VMK with an explicit [`VaultLockReason`].
    pub fn lock_now(&self, reason: VaultLockReason) {
        let mut guard = self.inner.lock();
        guard.unlocked_key = None;
        guard.lock_reason = Some(reason);
        guard.lock_epoch = guard.lock_epoch.wrapping_add(1);
    }

    /// Returns the active [`UnlockedUserVaultKey`] if unlocked and within `idle_timeout_ms`,
    /// refreshing `last_activity_ms`. Fails closed if locked or idle-expired.
    pub fn require_unlocked_key(
        &self,
        now_ms: i64,
    ) -> Result<UnlockedUserVaultKey, BotBrowserError> {
        let mut guard = self.inner.lock();
        if guard.unlocked_key.is_some()
            && now_ms.saturating_sub(guard.last_activity_ms) >= guard.idle_timeout_ms
        {
            guard.unlocked_key = None;
            guard.lock_reason = Some(VaultLockReason::IdleTimeout);
            guard.lock_epoch = guard.lock_epoch.wrapping_add(1);
        }
        match guard.unlocked_key.as_ref() {
            Some(key) => {
                guard.last_activity_ms = now_ms;
                Ok(key.clone())
            }
            None => {
                let reason = guard.lock_reason.unwrap_or(VaultLockReason::ManualLock);
                Err(BotBrowserError::PermissionDenied(format!(
                    "vault is locked ({reason:?})"
                )))
            }
        }
    }

    pub fn is_unlocked_at(&self, now_ms: i64) -> bool {
        self.poll_idle_timeout(now_ms);
        self.inner.lock().unlocked_key.is_some()
    }

    pub fn lock_reason(&self) -> Option<VaultLockReason> {
        self.inner.lock().lock_reason
    }

    pub fn lock_epoch(&self) -> u64 {
        self.inner.lock().lock_epoch
    }
}

/// Summary of one legacy `account_key_v1` (non-zero-knowledge) item discovered during a scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyAccountKeyItemFinding {
    pub credential_id: String,
    pub origin: String,
    pub account_hint: String,
    pub tier: VaultAssetTier,
    pub badge: VaultCustodyBadge,
}

/// Diagnostic report produced by [`scan_account_key_v1_legacy_items`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyAccountKeyScanReport {
    pub envelope_is_account_key_v1: bool,
    pub non_zk_tier0_count: usize,
    pub non_zk_total_count: usize,
    pub requires_migration: bool,
    pub findings: Vec<LegacyAccountKeyItemFinding>,
}

/// Result of migrating a legacy `account_key_v1` vault to a fresh CSPRNG `dual_factor_v2`
/// Zero-Knowledge VMK.
pub struct MigratedDualFactorVaultBundle {
    pub new_unlocked_key: UnlockedUserVaultKey,
    pub new_envelope: UserVaultKeyEnvelopeV2,
    pub fresh_recovery_key: Zeroizing<String>,
    pub resealed_password_blobs: Vec<EncryptedVaultBlob>,
    pub migrated_credentials_count: usize,
}

impl fmt::Debug for MigratedDualFactorVaultBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MigratedDualFactorVaultBundle")
            .field("new_envelope_kdf", &self.new_envelope.kdf_alg)
            .field("new_envelope_schema_v", &self.new_envelope.schema_v)
            .field("migrated_credentials_count", &self.migrated_credentials_count)
            .field("fresh_recovery_key", &"[REDACTED]")
            .finish()
    }
}

/// Scans `vault` against `envelope` for legacy `account_key_v1` non-zero-knowledge credentials,
/// stamping `custody_kdf_alg = "account_key_v1"` when the active envelope uses `account_key_v1`
/// so every affected credential surfaces [`VaultCustodyBadge::NonZeroKnowledgeLegacy`].
pub fn scan_account_key_v1_legacy_items(
    vault: &CredentialVault,
    envelope: Option<&UserVaultKeyEnvelope>,
) -> Result<LegacyAccountKeyScanReport, BotBrowserError> {
    let env_is_account_key = envelope
        .map(|e| e.kdf_alg.trim() == USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1)
        .unwrap_or(false);
    if env_is_account_key {
        vault.stamp_missing_custody_kdf_alg(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1)?;
    }

    let records = vault.list_all_security_records()?;
    let mut findings = Vec::new();
    let mut non_zk_tier0_count = 0usize;
    let mut non_zk_total_count = 0usize;

    for rec in records {
        let is_non_zk = rec.badge == VaultCustodyBadge::NonZeroKnowledgeLegacy
            || (env_is_account_key
                && rec.classification.sync_policy != VaultSyncPolicy::LocalOnly);
        if is_non_zk {
            non_zk_total_count += 1;
            if rec.classification.tier == VaultAssetTier::Tier0 {
                non_zk_tier0_count += 1;
            }
            findings.push(LegacyAccountKeyItemFinding {
                credential_id: rec.meta.credential_id,
                origin: rec.meta.origin,
                account_hint: rec.meta.account_hint,
                tier: rec.classification.tier,
                badge: VaultCustodyBadge::NonZeroKnowledgeLegacy,
            });
        }
    }

    let requires_migration = env_is_account_key || non_zk_total_count > 0;
    Ok(LegacyAccountKeyScanReport {
        envelope_is_account_key_v1: env_is_account_key,
        non_zk_tier0_count,
        non_zk_total_count,
        requires_migration,
        findings,
    })
}

/// Migrates a legacy `account_key_v1` vault to a brand-new CSPRNG 256-bit `VaultRootKey`
/// wrapped serially with `dual_factor_v2` (Passphrase Argon2id + local `VaultDeviceKey`):
/// 1. Generates a fresh client-only VMK (ensuring the server, which previously held the
///    `account_key_v1` KEK, has zero cryptographic knowledge of the new VMK).
/// 2. Atomically re-encrypts all local SQLite rows in `CredentialVault` under the new VMK
///    and updates `custody_kdf_alg` to `"dual_factor_v2"` (clearing the `non-ZK` badge).
/// 3. Re-seals all syncable (`CloudZkOnly`) credentials as Envelope v2 `EncryptedVaultBlob`s.
pub fn migrate_account_key_v1_to_dual_factor(
    user_id: u64,
    vault: &CredentialVault,
    new_passphrase: &str,
    device_key: &VaultDeviceKey,
    kdf_params: Argon2KdfParams,
    base_revision: i64,
) -> Result<MigratedDualFactorVaultBundle, BotBrowserError> {
    let (new_unlocked_key, new_envelope, fresh_recovery_key) =
        crate::e2ee_sync::UserVaultCrypto::initialize_with_dual_factor(
            user_id,
            new_passphrase,
            device_key,
            kdf_params,
        )?;

    let migrated_credentials_count = vault.rotate_master_key_and_reencrypt_all(
        *new_unlocked_key.as_bytes(),
        USER_VAULT_KDF_ALG_DUAL_FACTOR_V2,
    )?;

    let exported = vault.export_all_for_sync()?;
    let security_map: std::collections::HashMap<String, CredentialSecurityRecord> = vault
        .list_all_security_records()?
        .into_iter()
        .map(|r| (r.meta.credential_id.clone(), r))
        .collect();

    let mut resealed_password_blobs = Vec::new();
    let mut next_rev = base_revision.max(0);
    for item in &exported {
        if let Some(sec) = security_map.get(&item.credential_id) {
            if sec.classification.sync_policy == VaultSyncPolicy::LocalOnly {
                continue;
            }
        }
        next_rev += 1;
        let pt = Zeroizing::new(serde_json::to_vec(item).map_err(|e| {
            BotBrowserError::Crypto(format!("serialize migrated credential for sync: {e}"))
        })?);
        let blob = new_unlocked_key.seal_item(
            user_id,
            UserVaultCategory::Password,
            &item.credential_id,
            next_rev,
            &pt,
        )?;
        resealed_password_blobs.push(blob);
    }

    Ok(MigratedDualFactorVaultBundle {
        new_unlocked_key,
        new_envelope,
        fresh_recovery_key,
        resealed_password_blobs,
        migrated_credentials_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::MemoryMasterKeyStore;
    use tempfile::TempDir;

    #[test]
    fn tier_sync_policy_and_totp_custody_validation_and_badges() {
        assert!(
            VaultSyncPolicy::CloudAllowed
                .validate_for_tier(VaultAssetTier::Tier0)
                .is_err(),
            "Tier-0 must reject CloudAllowed"
        );
        VaultSyncPolicy::CloudZkOnly
            .validate_for_tier(VaultAssetTier::Tier0)
            .expect("Tier-0 allows CloudZkOnly");
        VaultSyncPolicy::LocalOnly
            .validate_for_tier(VaultAssetTier::Tier0)
            .expect("Tier-0 allows LocalOnly");
        VaultSyncPolicy::CloudAllowed
            .validate_for_tier(VaultAssetTier::Tier2)
            .expect("Tier-2 allows CloudAllowed");

        assert!(TotpCustodyPolicy::CoLocated.has_co_custody_risk());
        assert!(!TotpCustodyPolicy::DeviceOnly.has_co_custody_risk());
        assert!(!TotpCustodyPolicy::ExternalAuthenticator.has_co_custody_risk());

        assert_eq!(
            VaultCustodyBadge::from_classification(
                VaultSyncPolicy::CloudZkOnly,
                Some("account_key_v1")
            ),
            VaultCustodyBadge::NonZeroKnowledgeLegacy
        );
        assert!(
            !VaultCustodyBadge::NonZeroKnowledgeLegacy.is_zero_knowledge(),
            "account_key_v1 badge must report non-ZK"
        );
        assert_eq!(
            VaultCustodyBadge::from_classification(
                VaultSyncPolicy::CloudZkOnly,
                Some(USER_VAULT_KDF_ALG_DUAL_FACTOR_V2)
            ),
            VaultCustodyBadge::ZeroKnowledgeDualFactor
        );
    }

    #[test]
    fn dual_factor_serial_vmk_requires_both_passphrase_and_device_key() {
        let tmp = TempDir::new().expect("tempdir");
        let dev_path = tmp.path().join("device.key");
        let dev_key = VaultDeviceKey::load_or_create_file(&dev_path).expect("create device key");
        let other_dev_key = VaultDeviceKey::generate().expect("other device key");
        let user_id = 70_001u64;
        let pass = "DualFactor-Passphrase-#2027!";

        let (vmk, env, recovery_code) = UserVaultCrypto::initialize_with_dual_factor(
            user_id,
            pass,
            &dev_key,
            Argon2KdfParams::fast_for_tests(),
        )
        .expect("init dual_factor_v2");

        assert_eq!(env.schema_v, USER_VAULT_ENVELOPE_SCHEMA_V2);
        assert_eq!(env.kdf_alg, USER_VAULT_KDF_ALG_DUAL_FACTOR_V2);
        assert_eq!(env.tier.as_deref(), Some("tier0"));
        assert_eq!(env.zk, Some(true));
        assert_eq!(env.device_key_id.as_deref(), Some(dev_key.key_id()));
        assert_eq!(env.recovery_generation, 1);
        assert!(!env.recovery_used);

        // 1. Passphrase ONLY (without DeviceKey -> unlock_with_passphrase) MUST fail!
        assert!(
            UserVaultCrypto::unlock_with_passphrase(user_id, pass, &env).is_err(),
            "passphrase alone without local DeviceKey MUST fail to unlock dual_factor_v2"
        );

        // 2. Wrong DeviceKey + right Passphrase MUST fail!
        assert!(
            UserVaultCrypto::unlock_with_dual_factor(user_id, pass, &other_dev_key, &env).is_err(),
            "wrong DeviceKey with valid passphrase MUST fail"
        );

        // 3. Right DeviceKey + wrong Passphrase MUST fail!
        assert!(
            UserVaultCrypto::unlock_with_dual_factor(user_id, "WrongPass!", &dev_key, &env)
                .is_err(),
            "valid DeviceKey with wrong passphrase MUST fail"
        );

        // 4. Both right Passphrase AND right DeviceKey unlock exact VMK!
        let reloaded_dev = VaultDeviceKey::load_from_file(&dev_path)
            .expect("load device key")
            .expect("present");
        let unlocked =
            UserVaultCrypto::unlock_with_dual_factor(user_id, pass, &reloaded_dev, &env)
                .expect("dual-factor unlock");
        assert_eq!(unlocked.as_bytes(), vmk.as_bytes());

        // 5. Recovery code consumption marks `recovery_used = true` and blocks replay;
        //    rotating increments `recovery_generation = 2` and invalidates gen-1 code!
        let (recovered_vmk, used_env) =
            UserVaultCrypto::consume_recovery_key(user_id, &recovery_code, &env)
                .expect("first recovery consumption");
        assert_eq!(recovered_vmk.as_bytes(), vmk.as_bytes());
        assert!(used_env.recovery_used);
        assert!(used_env.recovery_wrapped_root_key_b64.is_none());

        assert!(
            UserVaultCrypto::consume_recovery_key(user_id, &recovery_code, &used_env).is_err(),
            "already-used recovery code MUST be rejected"
        );
        assert!(
            UserVaultCrypto::unlock_with_recovery_key_v2(user_id, &recovery_code, &used_env).is_err(),
            "unlock_with_recovery_key MUST reject used envelope"
        );

        let (rotated_env, gen2_code) =
            UserVaultCrypto::rotate_recovery_key(user_id, &recovered_vmk, &used_env)
                .expect("rotate recovery code to gen 2");
        assert_eq!(rotated_env.recovery_generation, 2);
        assert!(!rotated_env.recovery_used);
        assert!(
            UserVaultCrypto::consume_recovery_key(user_id, &recovery_code, &rotated_env).is_err(),
            "gen-1 recovery code MUST fail on gen-2 envelope"
        );
        let (recovered_gen2, _) =
            UserVaultCrypto::consume_recovery_key(user_id, &gen2_code, &rotated_env)
                .expect("gen-2 recovery code succeeds");
        assert_eq!(recovered_gen2.as_bytes(), vmk.as_bytes());
    }

    #[test]
    fn idle_and_screen_lock_auto_lock_wipes_in_memory_vmk() {
        let mgr = VaultAutoLockManager::new(60_000, true);
        assert!(mgr.require_unlocked_key(1_000).is_err());
        assert_eq!(mgr.lock_reason(), Some(VaultLockReason::InitialColdStart));

        let key = UnlockedUserVaultKey::from_bytes([0xAB; 32]);
        mgr.install_unlocked_key(key, 10_000);
        assert!(mgr.is_unlocked_at(40_000));
        let _ = mgr.require_unlocked_key(40_000).expect("active at 40s");
        assert!(mgr.is_unlocked_key_at_helper(95_000));

        assert!(mgr.require_unlocked_key(156_000).is_err());
        assert_eq!(mgr.lock_reason(), Some(VaultLockReason::IdleTimeout));

        mgr.install_unlocked_key(UnlockedUserVaultKey::from_bytes([0xCD; 32]), 200_000);
        assert!(mgr.on_screen_locked());
        assert!(mgr.require_unlocked_key(200_001).is_err());
        assert_eq!(mgr.lock_reason(), Some(VaultLockReason::ScreenLocked));
    }

    #[test]
    fn account_key_v1_scan_non_zk_badge_and_fresh_vmk_dual_factor_migration() {
        let user_id = 91_234u64;
        let wrap = AccountSyncWrapKey::from_bytes([0x31; 32]);
        let (legacy_env, legacy_vmk, _) =
            UserVaultCrypto::initialize_with_account_key(user_id, &wrap).expect("legacy init");
        assert!(!is_zero_knowledge_kdf_alg(&legacy_env.kdf_alg));

        let vault = CredentialVault::open_in_memory(&legacy_vmk).expect("open legacy vault");
        let cred = vault
            .store_credential(
                "https://github.com/login",
                "legacy_alice",
                "OldAccountKeySecret!1",
                Some("JBSWY3DPEHPK3PXP"),
                None,
                None,
            )
            .expect("store cred");
        let local_only_cred = vault
            .store_credential_with_classification(
                "https://internal.example.com",
                "ops_local",
                "LocalOnlySecret!2",
                None,
                None,
                None,
                VaultAssetClassification {
                    tier: VaultAssetTier::Tier0,
                    sync_policy: VaultSyncPolicy::LocalOnly,
                    totp_custody: TotpCustodyPolicy::None,
                    custody_kdf_alg: None,
                },
            )
            .expect("store local_only");

        let scan_before =
            scan_account_key_v1_legacy_items(&vault, Some(&legacy_env)).expect("scan before");
        assert!(scan_before.envelope_is_account_key_v1);
        assert!(scan_before.requires_migration);
        assert_eq!(scan_before.non_zk_tier0_count, 1);
        assert_eq!(scan_before.findings[0].credential_id, cred.credential_id);
        assert_eq!(
            scan_before.findings[0].badge,
            VaultCustodyBadge::NonZeroKnowledgeLegacy
        );

        let dev_key = VaultDeviceKey::generate().expect("dev key");
        let migrated = migrate_account_key_v1_to_dual_factor(
            user_id,
            &vault,
            "Migrated-ZK-Passphrase!9",
            &dev_key,
            Argon2KdfParams::fast_for_tests(),
            10,
        )
        .expect("migrate to dual_factor_v2");

        assert_ne!(
            migrated.new_unlocked_key.as_bytes(),
            legacy_vmk.as_bytes(),
            "migration MUST rotate away from server-known account_key_v1 VMK"
        );
        assert_eq!(migrated.migrated_credentials_count, 2);
        assert_eq!(migrated.resealed_password_blobs.len(), 1);
        assert_eq!(
            migrated.resealed_password_blobs[0].item_key,
            cred.credential_id
        );

        let dec1 = vault
            .decrypt_for_origin(&cred.credential_id, "https://github.com", None)
            .expect("decrypt migrated cred 1");
        assert_eq!(&*dec1.password, "OldAccountKeySecret!1");
        let dec2 = vault
            .decrypt_for_origin(
                &local_only_cred.credential_id,
                "https://internal.example.com",
                None,
            )
            .expect("decrypt migrated local cred 2");
        assert_eq!(&*dec2.password, "LocalOnlySecret!2");

        let scan_after = scan_account_key_v1_legacy_items(&vault, Some(&migrated.new_envelope))
            .expect("scan after");
        assert!(!scan_after.requires_migration);
        assert_eq!(scan_after.non_zk_total_count, 0);
        let rec_after = vault
            .get_security_record(&cred.credential_id)
            .expect("security record after");
        assert_eq!(rec_after.badge, VaultCustodyBadge::ZeroKnowledgeDualFactor);

        assert_eq!(
            PulledVaultCategory::classify("password"),
            PulledVaultCategory::Known(UserVaultCategory::Password)
        );
        assert_eq!(
            PulledVaultCategory::classify("vault_future_hardware_enclave_v9"),
            PulledVaultCategory::Unknown("vault_future_hardware_enclave_v9".to_string())
        );

        let mut server_store: Vec<RawPulledVaultItem> = vec![
            RawPulledVaultItem {
                category: "password".to_string(),
                item_key: "cred_1".to_string(),
                revision: 1,
                nonce_b64: "bm9uY2Ux".to_string(),
                ciphertext_b64: "Y3Qx".to_string(),
                deleted: false,
                updated_at_ms: 100,
                schema_v: 1,
                tier: Some("tier0".to_string()),
                zk: Some(true),
            },
            RawPulledVaultItem {
                category: "vault_payment".to_string(),
                item_key: "card_visa_1".to_string(),
                revision: 2,
                nonce_b64: "bm9uY2Uy".to_string(),
                ciphertext_b64: "Y3Qy".to_string(),
                deleted: false,
                updated_at_ms: 200,
                schema_v: 2,
                tier: Some("tier0".to_string()),
                zk: Some(true),
            },
            RawPulledVaultItem {
                category: "vault_env_secret".to_string(),
                item_key: "env_prod_key".to_string(),
                revision: 3,
                nonce_b64: "bm9uY2Uz".to_string(),
                ciphertext_b64: "Y3Qz".to_string(),
                deleted: false,
                updated_at_ms: 300,
                schema_v: 2,
                tier: Some("tier0".to_string()),
                zk: Some(true),
            },
        ];
        let pulled = filter_pulled_items_for_legacy_v1_client(0, 3, server_store.clone());
        assert_eq!(pulled.latest_revision, 3);
        assert_eq!(pulled.accepted_v1_items.len(), 1);
        assert_eq!(pulled.accepted_v1_items[0].category, "password");
        assert_eq!(
            pulled.skipped_unknown_categories,
            vec!["vault_payment".to_string(), "vault_env_secret".to_string()]
        );
        server_store.push(RawPulledVaultItem {
            category: "browser_history".to_string(),
            item_key: "hist_1".to_string(),
            revision: 4,
            nonce_b64: "bm9uY2U0".to_string(),
            ciphertext_b64: "Y3Q0".to_string(),
            deleted: false,
            updated_at_ms: 400,
            schema_v: 1,
            tier: None,
            zk: None,
        });
        assert!(server_store.iter().any(|i| i.category == "vault_payment" && !i.deleted && i.ciphertext_b64 == "Y3Qy"));
        assert!(server_store.iter().any(|i| i.category == "vault_env_secret" && !i.deleted && i.ciphertext_b64 == "Y3Qz"));

        let legacy_json = serde_json::json!({
            "key_version": 1,
            "kdf_alg": "argon2id",
            "kdf_salt_b64": BASE64_STANDARD.encode([0x11u8; 16]),
            "kdf_params": { "m_cost_kib": 1024, "t_cost": 1, "p_cost": 1 },
            "wrapped_root_key_b64": BASE64_STANDARD.encode([0x22u8; 60]),
            "recovery_wrapped_root_key_b64": null,
            "updated_at_ms": 123456
        });
        let parsed_v2: UserVaultKeyEnvelopeV2 =
            serde_json::from_value(legacy_json).expect("v1 json into UserVaultKeyEnvelopeV2");
        assert_eq!(parsed_v2.schema_v, 1);
        assert_eq!(parsed_v2.recovery_generation, 1);
        assert!(!parsed_v2.recovery_used);
        assert!(
            UserVaultCrypto::rewrap_root_key_with_account_key_v2(
                user_id,
                &migrated.new_unlocked_key,
                &migrated.new_envelope,
                &wrap,
            )
            .is_err(),
            "Tier-0 dual_factor_v2 envelope MUST refuse downgrade to account_key_v1"
        );

        let v2_blob = migrated
            .new_unlocked_key
            .seal_item_v2(
                user_id,
                VaultSyncCategoryV2::VaultPayment,
                VaultAssetTier::Tier0,
                "card_1",
                1,
                br#"{"last4":"4242"}"#,
            )
            .expect("seal v2 payment item");
        let opened = migrated
            .new_unlocked_key
            .open_item_v2(user_id, &v2_blob)
            .expect("open v2 payment item");
        assert_eq!(&*opened, br#"{"last4":"4242"}"#);
        let mut tampered_tier = v2_blob.clone();
        tampered_tier.tier = VaultAssetTier::Tier2;
        assert!(
            migrated
                .new_unlocked_key
                .open_item_v2(user_id, &tampered_tier)
                .is_err(),
            "tampering tier on Envelope v2 item MUST fail AEAD authentication"
        );

        let _ = MemoryMasterKeyStore::new();
    }
}

#[cfg(test)]
impl VaultAutoLockManager {
    fn is_unlocked_key_at_helper(&self, now_ms: i64) -> bool {
        self.require_unlocked_key(now_ms).is_ok()
    }
}
