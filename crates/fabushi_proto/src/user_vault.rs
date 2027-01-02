use serde::{Deserialize, Serialize};

pub const USER_VAULT_CATEGORY_PASSWORD: &str = "password";
pub const USER_VAULT_CATEGORY_BROWSER_COOKIE: &str = "browser_cookie";
pub const USER_VAULT_CATEGORY_AI_OAUTH: &str = "ai_oauth";
pub const USER_VAULT_CATEGORY_BROWSER_HISTORY: &str = "browser_history";
pub const USER_VAULT_CATEGORY_BROWSER_BOOKMARKS: &str = "browser_bookmarks";
pub const USER_VAULT_CATEGORY_BROWSER_TABS: &str = "browser_tabs";
pub const USER_VAULT_CATEGORY_BROWSER_SETTINGS: &str = "browser_settings";
pub const USER_VAULT_CATEGORY_FINGERPRINT_PROFILE: &str = "fingerprint_profile";

// Stage 1 / Stage 2 Envelope v2 extended vault categories:
pub const USER_VAULT_CATEGORY_VAULT_LOGIN: &str = "vault_login";
pub const USER_VAULT_CATEGORY_VAULT_PAYMENT: &str = "vault_payment";
pub const USER_VAULT_CATEGORY_VAULT_CONTACT: &str = "vault_contact";
pub const USER_VAULT_CATEGORY_VAULT_ENV_SECRET: &str = "vault_env_secret";
pub const USER_VAULT_CATEGORY_VAULT_MANAGED_ACCOUNT: &str = "vault_managed_account";

pub const USER_VAULT_KDF_ALG_ARGON2ID: &str = "argon2id";
pub const USER_VAULT_KDF_ALG_SPLIT_KEY_V2: &str = "split_key_v2";
pub const USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2: &str = "device_keychain_v2";
pub const USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1: &str = "account_key_v1";
pub const USER_VAULT_KDF_ALG_DUAL_FACTOR_V2: &str = "dual_factor_v2";

pub const USER_VAULT_TIER_0: &str = "tier0";
pub const USER_VAULT_TIER_1: &str = "tier1";
pub const USER_VAULT_TIER_2: &str = "tier2";

pub const USER_VAULT_ENVELOPE_SCHEMA_V1: u32 = 1;
pub const USER_VAULT_ENVELOPE_SCHEMA_V2: u32 = 2;

pub const DEVICE_SYNC_CODE_DOMAIN_V1: &[u8] = b"gpui-telegram/device-sync-code/v1";

/// Returns `true` if `category` belongs to the legacy v1 8-category browser sync pull set.
/// Legacy v1 sync pull consumers skip unknown categories cleanly without overwriting or deleting them.
pub fn is_legacy_v1_sync_pull_category(category: &str) -> bool {
    matches!(
        category.trim(),
        USER_VAULT_CATEGORY_PASSWORD
            | USER_VAULT_CATEGORY_BROWSER_COOKIE
            | USER_VAULT_CATEGORY_AI_OAUTH
            | USER_VAULT_CATEGORY_BROWSER_HISTORY
            | USER_VAULT_CATEGORY_BROWSER_BOOKMARKS
            | USER_VAULT_CATEGORY_BROWSER_TABS
            | USER_VAULT_CATEGORY_BROWSER_SETTINGS
            | USER_VAULT_CATEGORY_FINGERPRINT_PROFILE
    )
}

/// Returns `true` when `category` is unconditionally classified as Tier-0 under Envelope v2.
pub fn is_tier0_vault_v2_category(category: &str) -> bool {
    matches!(
        category.trim(),
        USER_VAULT_CATEGORY_VAULT_LOGIN
            | USER_VAULT_CATEGORY_VAULT_PAYMENT
            | USER_VAULT_CATEGORY_VAULT_ENV_SECRET
    )
}

fn default_envelope_schema_v1() -> u32 {
    USER_VAULT_ENVELOPE_SCHEMA_V1
}

fn default_recovery_generation_v1() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultKeyEnvelopeDto {
    pub key_version: u32,
    pub kdf_alg: String,
    pub kdf_salt_b64: String,
    pub kdf_m_cost_kib: u32,
    pub kdf_t_cost: u32,
    pub kdf_p_cost: u32,
    pub wrapped_root_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_wrapped_root_key_b64: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Stage 1 Envelope v2 wire DTO flattening [`UserVaultKeyEnvelopeDto`] so v1 and v2 JSON payloads
/// interoperate seamlessly on `/api/v1/user-vault/envelope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultKeyEnvelopeV2Dto {
    #[serde(flatten)]
    pub base: UserVaultKeyEnvelopeDto,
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

impl std::ops::Deref for UserVaultKeyEnvelopeV2Dto {
    type Target = UserVaultKeyEnvelopeDto;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl From<UserVaultKeyEnvelopeDto> for UserVaultKeyEnvelopeV2Dto {
    fn from(base: UserVaultKeyEnvelopeDto) -> Self {
        let zk = base.kdf_alg.trim() != USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1;
        Self {
            base,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V1,
            tier: None,
            zk: Some(zk),
            device_key_id: None,
            recovery_generation: 1,
            recovery_used: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultItemDto {
    pub category: String,
    pub item_key: String,
    pub revision: i64,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Envelope v2 item wire DTO flattening [`UserVaultItemDto`] with `schema_v`, `tier`, `zk`, and `kdf_alg`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultItemV2Dto {
    #[serde(flatten)]
    pub base: UserVaultItemDto,
    #[serde(default = "default_envelope_schema_v1")]
    pub schema_v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zk: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_alg: Option<String>,
}

impl std::ops::Deref for UserVaultItemV2Dto {
    type Target = UserVaultItemDto;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertUserVaultItemRequest {
    #[serde(default)]
    pub expected_revision: Option<i64>,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    #[serde(default)]
    pub deleted: bool,
}

/// Envelope v2 item upsert request flattening [`UpsertUserVaultItemRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertUserVaultItemV2Request {
    #[serde(flatten)]
    pub base: UpsertUserVaultItemRequest,
    #[serde(default = "default_envelope_schema_v1")]
    pub schema_v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zk: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_alg: Option<String>,
}

impl std::ops::Deref for UpsertUserVaultItemV2Request {
    type Target = UpsertUserVaultItemRequest;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl From<UpsertUserVaultItemRequest> for UpsertUserVaultItemV2Request {
    fn from(base: UpsertUserVaultItemRequest) -> Self {
        Self {
            base,
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V1,
            tier: None,
            zk: None,
            kdf_alg: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertUserVaultItemResponse {
    pub ok: bool,
    pub category: String,
    pub item_key: String,
    pub revision: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultEnvelopeResponse {
    pub envelope: Option<UserVaultKeyEnvelopeDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultEnvelopeV2Response {
    pub envelope: Option<UserVaultKeyEnvelopeV2Dto>,
}

/// Authenticated per-user 256-bit wrap key returned by `GET /api/v1/user-vault/account-wrap-key`
/// for Chrome-style zero-friction account sync (`account_key_v1`). Redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountWrapKeyResponse {
    pub key_version: u32,
    pub wrap_key_b64: String,
}

impl std::fmt::Debug for AccountWrapKeyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountWrapKeyResponse")
            .field("key_version", &self.key_version)
            .field("wrap_key_b64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultSyncPullResponse {
    pub latest_revision: i64,
    pub items: Vec<UserVaultItemDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserVaultSyncPullV2Response {
    pub latest_revision: i64,
    pub items: Vec<UserVaultItemV2Dto>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArchiveLocalBotReplyRequest {
    pub bot_user_id: i64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_msg_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_nonce: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<i64>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generative_card: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveLocalBotReplyResponse {
    pub message_id: i64,
    pub pts: u64,
    pub date_ms: i64,
}

/// Argon2id KDF cost parameters exchanged during Split-Key V2 authentication and key wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Argon2KdfParamsDto {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for Argon2KdfParamsDto {
    fn default() -> Self {
        Self {
            m_cost_kib: 65_536,
            t_cost: 3,
            p_cost: 1,
        }
    }
}

/// Query payload for `GET /api/v1/auth/kdf-params?username=<str>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KdfParamsQuery {
    #[serde(default, alias = "username")]
    pub username_or_email: String,
}

/// Response returned by `GET /api/v1/auth/kdf-params`.
/// Missing users receive `auth_version = 2` with a deterministic HMAC fake salt to prevent enumeration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParamsResponse {
    pub auth_version: i32,
    pub auth_salt_b64: String,
    pub kdf_params: Argon2KdfParamsDto,
}

/// Wire-compatible registration payload supporting Split-Key V2 (`auth_verifier_b64`, zero raw password)
/// and V1 fallback (`password`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SplitKeyRegisterRequest {
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub auto_welcome: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_salt_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_verifier_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_params: Option<Argon2KdfParamsDto>,
}

/// Wire-compatible email registration payload supporting Split-Key V2 (`auth_verifier_b64`, zero raw password).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SplitKeyEmailRegisterRequest {
    pub email: String,
    pub code: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default)]
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_salt_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_verifier_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_params: Option<Argon2KdfParamsDto>,
}

/// Wire-compatible login payload supporting Split-Key V2 (`auth_verifier_b64` + empty `password`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SplitKeyLoginRequest {
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_verifier_b64: Option<String>,
}

/// Authenticated payload for silent V1 -> Split-Key V2 upgrade (`POST /api/v1/auth/upgrade-split-key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeSplitKeyRequest {
    pub old_password: String,
    pub auth_salt_b64: String,
    pub auth_verifier_b64: String,
    pub kdf_params: Argon2KdfParamsDto,
}

/// Authenticated payload for password rotation (`POST /api/v1/auth/change-password`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub old_secret: String,
    pub auth_version: i32,
    pub new_auth_salt_b64: String,
    pub new_auth_verifier_b64: String,
    pub new_kdf_params: Argon2KdfParamsDto,
}

/// Response returned after upgrading to Split-Key V2 or changing password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthCustodyUpdateResponse {
    pub ok: bool,
    pub auth_version: i32,
}

/// Initiates an X25519 Device Trust Ring sync request (`POST /api/v1/user-vault/device-sync/request`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSyncRequestBody {
    pub device_name: String,
    pub device_public_key_b64: String,
}

/// Response returned when creating a new Device Trust Ring sync request (timestamps are Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSyncRequestResponse {
    pub request_id: String,
    pub verification_code: String,
    pub expires_at: i64,
}

/// Pending Device Trust Ring approval entry returned to trusted devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDeviceSyncItem {
    pub request_id: String,
    pub device_name: String,
    pub device_public_key_b64: String,
    pub verification_code: String,
    pub status: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// List response returned by `GET /api/v1/user-vault/device-sync/pending`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDeviceSyncListResponse {
    pub items: Vec<PendingDeviceSyncItem>,
}

/// Payload sent by an approving trusted device (`POST /api/v1/user-vault/device-sync/{request_id}/approve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveDeviceSyncRequest {
    pub approver_ephemeral_pub_b64: String,
    pub encrypted_root_key_b64: String,
    pub nonce_b64: String,
}

/// Action acknowledgment returned by `approve` and `deny` endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSyncActionResponse {
    pub ok: bool,
    pub request_id: String,
    pub status: String,
}

/// Polling response returned by `GET /api/v1/user-vault/device-sync/{request_id}/status`.
/// On the first `"approved"` read, ciphertext columns are atomically wiped in SQLite (`status = "consumed"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSyncStatusResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approver_ephemeral_pub_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_root_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce_b64: Option<String>,
    pub expires_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_v1_and_v2_wire_json_interoperate_cleanly() {
        let v2 = UserVaultKeyEnvelopeV2Dto {
            base: UserVaultKeyEnvelopeDto {
                key_version: 2,
                kdf_alg: USER_VAULT_KDF_ALG_DUAL_FACTOR_V2.to_string(),
                kdf_salt_b64: "AAAAAAAAAAAAAAAAAAAAAA==".to_string(),
                kdf_m_cost_kib: 65536,
                kdf_t_cost: 3,
                kdf_p_cost: 1,
                wrapped_root_key_b64: "BBBBBBBBBBBBBBBBBBBBBB==".to_string(),
                recovery_wrapped_root_key_b64: None,
                updated_at_ms: 999,
            },
            schema_v: USER_VAULT_ENVELOPE_SCHEMA_V2,
            tier: Some(USER_VAULT_TIER_0.to_string()),
            zk: Some(true),
            device_key_id: Some("dkey_0123456789abcdef".to_string()),
            recovery_generation: 2,
            recovery_used: true,
        };
        let wire = serde_json::to_string(&UserVaultEnvelopeV2Response {
            envelope: Some(v2.clone()),
        })
        .expect("serialize v2");
        let as_v1: UserVaultEnvelopeResponse =
            serde_json::from_str(&wire).expect("v1 client deserializes v2 response");
        assert_eq!(as_v1.envelope.unwrap().kdf_alg, "dual_factor_v2");

        let v1_wire = serde_json::to_string(&v2.base).unwrap();
        let upgraded: UserVaultKeyEnvelopeV2Dto =
            serde_json::from_str(&v1_wire).expect("v2 server deserializes v1 request");
        assert_eq!(upgraded.schema_v, 1);
        assert_eq!(upgraded.recovery_generation, 1);
        assert!(!upgraded.recovery_used);
    }
}
