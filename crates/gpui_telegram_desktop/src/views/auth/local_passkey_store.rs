//! Genuine cross-platform local WebAuthn ES256 (P-256) Passkey authenticator and protected keystore.
//!
//! Security model:
//! - Stores credential records atomically at `<app_root>/global/passkey_keystore.json` (`0o600`).
//! - Newly created passkeys NEVER store raw plaintext private keys on disk. Private keys are sealed
//!   using ChaCha20-Poly1305 AEAD bound to credential & server AAD under one of three modes:
//!   1. `OsDeviceAuth`: 256-bit wrapping key stored in native OS Keyring (`com.fabushi.harness.passkey`)
//!      + requires live OS user verification (macOS Touch ID / Apple Watch / macOS Login Password).
//!   2. `PasskeyPin`: 256-bit key derived via Argon2id from a user-chosen Passkey PIN (≥ 4 chars).
//!   3. `OsAndPin`: dual-factor wrapping combining OS Keyring + Argon2id(PIN) + live OS verification.
//! - Legacy plaintext records from older builds are detected as `LegacyUnprotected`, still require
//!   explicit user verification on login, and can be upgraded in-place to encrypted storage.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use fabushi_harness::brand::KeyringServicePolicy;
use fabushi_harness::vault::{OsKeyringProvider, SecretStore};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::views::app_shell::account_isolation::AccountStorageLayout;

pub const PASSKEY_KEYSTORE_FILENAME: &str = "passkey_keystore.json";
pub const MIN_PASSKEY_PIN_LEN: usize = 4;
pub const MAX_PASSKEY_PIN_LEN: usize = 128;

const ENC_V1_OS_PREFIX: &str = "enc:v1:os_keyring:";
const ENC_V1_PIN_PREFIX: &str = "enc:v1:pin:";
const ENC_V1_DUAL_PREFIX: &str = "enc:v1:os_and_pin:";

/// How a locally stored passkey private key is protected and verified before signing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasskeyProtectionMode {
    /// Protected by OS Keyring wrapping + live OS user verification (Touch ID / macOS Password).
    OsDeviceAuth,
    /// Protected by Argon2id(PIN) + ChaCha20-Poly1305 AEAD encryption.
    PasskeyPin,
    /// Protected by BOTH OS Keyring / live OS user verification AND Passkey PIN.
    OsAndPin,
    /// Legacy plaintext record from prior builds; requires verification & upgrade.
    LegacyUnprotected,
}

impl PasskeyProtectionMode {
    pub fn requires_os_auth(self) -> bool {
        matches!(self, Self::OsDeviceAuth | Self::OsAndPin)
    }

    pub fn requires_pin(self) -> bool {
        matches!(self, Self::PasskeyPin | Self::OsAndPin)
    }

    pub fn is_legacy(self) -> bool {
        matches!(self, Self::LegacyUnprotected)
    }

    pub fn badge_localized(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::OsDeviceAuth, true) => "系统验证 · 钥匙串加密",
            (Self::OsDeviceAuth, false) => "OS Auth · Keychain",
            (Self::PasskeyPin, true) => "PIN 加密保护",
            (Self::PasskeyPin, false) => "PIN Protected",
            (Self::OsAndPin, true) => "系统验证 + PIN 双重保护",
            (Self::OsAndPin, false) => "OS Auth + PIN",
            (Self::LegacyUnprotected, true) => "旧版未加密 · 需验证升级",
            (Self::LegacyUnprotected, false) => "Legacy · Upgrade Needed",
        }
    }
}

/// Verified user-presence / user-verification inputs supplied to [`sign_webauthn_assertion_verified`].
#[derive(Clone, Copy)]
pub struct PasskeyVerificationInput<'a> {
    /// Must ONLY be set `true` after live OS user verification (e.g., macOS `LAContext`) succeeded.
    pub os_verified: bool,
    /// Optional Passkey PIN entered by the user during the ceremony.
    pub pin: Option<&'a str>,
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct LocalPasskeyRecord {
    #[zeroize(skip)]
    pub credential_id: String,
    #[zeroize(skip)]
    pub server_url: String,
    #[zeroize(skip)]
    pub user_id: u64,
    #[zeroize(skip)]
    pub username: String,
    #[zeroize(skip)]
    pub device_name: String,
    #[zeroize(skip)]
    pub algorithm: String,
    pub private_key_b64: String,
    #[zeroize(skip)]
    pub public_key_b64: String,
    #[zeroize(skip)]
    pub sign_count: u32,
    #[zeroize(skip)]
    pub created_at_ms: i64,
}

impl LocalPasskeyRecord {
    /// Infers the protection mode directly from the versioned private-key envelope.
    pub fn protection_mode(&self) -> PasskeyProtectionMode {
        let raw = self.private_key_b64.trim();
        if raw.starts_with(ENC_V1_OS_PREFIX) {
            PasskeyProtectionMode::OsDeviceAuth
        } else if raw.starts_with(ENC_V1_PIN_PREFIX) {
            PasskeyProtectionMode::PasskeyPin
        } else if raw.starts_with(ENC_V1_DUAL_PREFIX) {
            PasskeyProtectionMode::OsAndPin
        } else {
            PasskeyProtectionMode::LegacyUnprotected
        }
    }
}

impl std::fmt::Debug for LocalPasskeyRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPasskeyRecord")
            .field("credential_id", &self.credential_id)
            .field("server_url", &self.server_url)
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("device_name", &self.device_name)
            .field("algorithm", &self.algorithm)
            .field("protection_mode", &self.protection_mode())
            .field("private_key_b64", &"[REDACTED]")
            .field("sign_count", &self.sign_count)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalPasskeyMeta {
    #[serde(default)]
    pub last_used_at_ms: i64,
    #[serde(default)]
    pub upgraded_at_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PasskeyKeystoreFile {
    #[serde(default)]
    records: Vec<LocalPasskeyRecord>,
    #[serde(default)]
    metadata: HashMap<String, LocalPasskeyMeta>,
}

pub fn normalize_server_key(server_url: &str) -> String {
    server_url.trim().trim_end_matches('/').to_ascii_lowercase()
}

pub fn keystore_path(app_root_dir: &Path) -> PathBuf {
    AccountStorageLayout::new(app_root_dir)
        .global_dir()
        .join(PASSKEY_KEYSTORE_FILENAME)
}

/// Validates a user-entered Passkey PIN for strength and safety.
pub fn validate_passkey_pin(pin: &str, is_zh: bool) -> Result<(), String> {
    let char_len = pin.chars().count();
    if char_len < MIN_PASSKEY_PIN_LEN {
        return Err(if is_zh {
            format!("通行密钥 PIN 至少需要 {} 位字符", MIN_PASSKEY_PIN_LEN)
        } else {
            format!(
                "Passkey PIN must be at least {} characters",
                MIN_PASSKEY_PIN_LEN
            )
        });
    }
    if char_len > MAX_PASSKEY_PIN_LEN {
        return Err(if is_zh {
            format!("通行密钥 PIN 不能超过 {} 位字符", MAX_PASSKEY_PIN_LEN)
        } else {
            format!(
                "Passkey PIN must be at most {} characters",
                MAX_PASSKEY_PIN_LEN
            )
        });
    }
    if pin.chars().any(char::is_control) {
        return Err(if is_zh {
            "通行密钥 PIN 不能包含控制字符".to_string()
        } else {
            "Passkey PIN cannot contain control characters".to_string()
        });
    }
    Ok(())
}

/// Produces a friendly, recognizable default passkey label for the current machine.
pub fn default_device_passkey_name(is_zh: bool) -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().trim_end_matches(".local").to_string())
        .filter(|s| !s.is_empty());
    let os_label = match std::env::consts::OS {
        "macos" => "Mac",
        "windows" => "Windows PC",
        "linux" => "Linux Desktop",
        other => other,
    };
    let device = host.unwrap_or_else(|| os_label.to_string());
    if is_zh {
        format!("{device} · 通行密钥")
    } else {
        format!("{device} Passkey")
    }
}

fn load_keystore_file(app_root_dir: &Path) -> PasskeyKeystoreFile {
    let path = keystore_path(app_root_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return PasskeyKeystoreFile::default();
    };
    serde_json::from_str::<PasskeyKeystoreFile>(&raw).unwrap_or_default()
}

fn save_keystore_file(app_root_dir: &Path, file: &PasskeyKeystoreFile) -> Result<(), String> {
    let layout = AccountStorageLayout::new(app_root_dir);
    let global_dir = layout.ensure_global_dir();
    let final_path = global_dir.join(PASSKEY_KEYSTORE_FILENAME);
    let tmp_path = global_dir.join(format!(
        ".passkey_keystore.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let payload = Zeroizing::new(
        serde_json::to_string_pretty(file)
            .map_err(|e| format!("Failed to serialize passkey keystore: {e}"))?,
    );
    fs::write(&tmp_path, payload.as_bytes())
        .map_err(|e| format!("Failed to write passkey keystore temp file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to persist passkey keystore atomically: {e}")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&final_path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn passkey_keyring_store() -> SecretStore<OsKeyringProvider> {
    SecretStore::open_os_keyring(KeyringServicePolicy::for_component("passkey", &[]))
}

fn keyring_account_for(credential_id: &str) -> String {
    format!("passkey_wrap_v1:{credential_id}")
}

fn envelope_aad(credential_id: &str, server_url: &str) -> Vec<u8> {
    format!(
        "fabushi-passkey-v1:{}:{}",
        credential_id.trim(),
        normalize_server_key(server_url)
    )
    .into_bytes()
}

fn derive_pin_key(pin: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(19_456, 2, 1, Some(32))
        .map_err(|e| format!("Argon2id parameter error: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(pin.as_bytes(), salt, out.as_mut())
        .map_err(|e| format!("Failed to derive passkey PIN key: {e}"))?;
    Ok(out)
}

fn combine_dual_key(os_key: &[u8; 32], pin_key: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(b"fabushi-passkey-dual-v1:");
    hasher.update(os_key);
    hasher.update(pin_key);
    let digest = hasher.finalize();
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&digest);
    out
}

fn seal_private_key(
    sk_bytes: &[u8; 32],
    credential_id: &str,
    server_url: &str,
    mode: PasskeyProtectionMode,
    pin: Option<&str>,
) -> Result<String, String> {
    let aad = envelope_aad(credential_id, server_url);
    match mode {
        PasskeyProtectionMode::OsDeviceAuth => {
            let store = passkey_keyring_store();
            let account = keyring_account_for(credential_id);
            let wrap_key = store.load_or_create_master_key(&account, false).map_err(|e| {
                format!(
                    "系统钥匙串不可用，无法加密保存通行密钥（请解锁系统钥匙串或改用 PIN 模式）: {e}"
                )
            })?;
            let sealed = SecretStore::<OsKeyringProvider>::seal_bytes(&wrap_key, &aad, sk_bytes)
                .map_err(|e| format!("Failed to seal passkey with OS keyring: {e}"))?;
            Ok(format!(
                "{ENC_V1_OS_PREFIX}{}",
                URL_SAFE_NO_PAD.encode(sealed)
            ))
        }
        PasskeyProtectionMode::PasskeyPin => {
            let pin = pin.ok_or_else(|| "需要提供通行密钥 PIN 以加密私钥".to_string())?;
            validate_passkey_pin(pin, true)?;
            let mut salt = [0u8; 16];
            getrandom::getrandom(&mut salt)
                .map_err(|e| format!("OS CSPRNG unavailable for passkey salt: {e}"))?;
            let pin_key = derive_pin_key(pin, &salt)?;
            let sealed = SecretStore::<OsKeyringProvider>::seal_bytes(&pin_key, &aad, sk_bytes)
                .map_err(|e| format!("Failed to seal passkey with PIN: {e}"))?;
            Ok(format!(
                "{ENC_V1_PIN_PREFIX}{}:{}",
                URL_SAFE_NO_PAD.encode(salt),
                URL_SAFE_NO_PAD.encode(sealed)
            ))
        }
        PasskeyProtectionMode::OsAndPin => {
            let pin = pin.ok_or_else(|| "双重保护模式需要提供通行密钥 PIN".to_string())?;
            validate_passkey_pin(pin, true)?;
            let store = passkey_keyring_store();
            let account = keyring_account_for(credential_id);
            let os_key = store.load_or_create_master_key(&account, false).map_err(|e| {
                format!(
                    "系统钥匙串不可用，无法创建双重保护通行密钥（请解锁钥匙串或改用 PIN 模式）: {e}"
                )
            })?;
            let mut salt = [0u8; 16];
            getrandom::getrandom(&mut salt)
                .map_err(|e| format!("OS CSPRNG unavailable for passkey salt: {e}"))?;
            let pin_key = derive_pin_key(pin, &salt)?;
            let dual_key = combine_dual_key(&os_key, &pin_key);
            let sealed = SecretStore::<OsKeyringProvider>::seal_bytes(&dual_key, &aad, sk_bytes)
                .map_err(|e| format!("Failed to seal passkey with OS+PIN: {e}"))?;
            Ok(format!(
                "{ENC_V1_DUAL_PREFIX}{}:{}",
                URL_SAFE_NO_PAD.encode(salt),
                URL_SAFE_NO_PAD.encode(sealed)
            ))
        }
        PasskeyProtectionMode::LegacyUnprotected => {
            Err("禁止创建未受保护的明文通行密钥".to_string())
        }
    }
}

fn decode_hex_32(raw: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let s = raw.trim();
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Corrupted OS keyring passkey wrapping key encoding".into());
    }
    let mut out = Zeroizing::new([0u8; 32]);
    let bytes = s.as_bytes();
    for i in 0..32 {
        let pair = std::str::from_utf8(&bytes[i * 2..i * 2 + 2]).unwrap_or("");
        out[i] = u8::from_str_radix(pair, 16)
            .map_err(|_| "Corrupted OS keyring passkey wrapping key hex".to_string())?;
    }
    if out.iter().all(|&b| b == 0) {
        return Err("Rejected all-zero OS keyring passkey wrapping key".into());
    }
    Ok(out)
}

fn read_existing_os_wrap_key(credential_id: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let store = passkey_keyring_store();
    let account = keyring_account_for(credential_id);
    let Some(found) = store
        .get_secret(&account, false)
        .map_err(|e| format!("无法访问系统钥匙串读取通行密钥解封密钥: {e}"))?
    else {
        return Err("系统钥匙串中未找到该通行密钥的解封密钥，请用密码登录后重新绑定通行密钥".into());
    };
    decode_hex_32(&found.secret)
}

fn unseal_raw_p256_bytes(
    rec: &LocalPasskeyRecord,
    verification: PasskeyVerificationInput<'_>,
) -> Result<(Zeroizing<[u8; 32]>, Option<PasskeyProtectionMode>), String> {
    let raw = rec.private_key_b64.trim();
    let aad = envelope_aad(&rec.credential_id, &rec.server_url);

    if let Some(rest) = raw.strip_prefix(ENC_V1_OS_PREFIX) {
        if !verification.os_verified {
            return Err("此通行密钥需要通过系统身份验证（触控 ID / 系统密码）后才能使用".into());
        }
        let sealed = URL_SAFE_NO_PAD
            .decode(rest)
            .map_err(|e| format!("Corrupted OS-sealed passkey blob: {e}"))?;
        let os_key = read_existing_os_wrap_key(&rec.credential_id)?;
        let plain = SecretStore::<OsKeyringProvider>::open_bytes(&os_key, &aad, &sealed)
            .map_err(|_| "无法使用系统钥匙串解密该通行密钥（密钥可能已变更或损坏）".to_string())?;
        return bytes_to_p256_array(&plain).map(|k| (k, None));
    }

    if let Some(rest) = raw.strip_prefix(ENC_V1_PIN_PREFIX) {
        let pin = verification
            .pin
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "请输入通行密钥 PIN 以验证身份".to_string())?;
        let (salt_b64, ct_b64) = rest
            .split_once(':')
            .ok_or_else(|| "Corrupted PIN-sealed passkey format".to_string())?;
        let salt = URL_SAFE_NO_PAD
            .decode(salt_b64)
            .map_err(|e| format!("Corrupted passkey salt: {e}"))?;
        let sealed = URL_SAFE_NO_PAD
            .decode(ct_b64)
            .map_err(|e| format!("Corrupted passkey ciphertext: {e}"))?;
        let pin_key = derive_pin_key(pin, &salt)?;
        let plain = SecretStore::<OsKeyringProvider>::open_bytes(&pin_key, &aad, &sealed)
            .map_err(|_| "通行密钥 PIN 错误，请重试".to_string())?;
        return bytes_to_p256_array(&plain).map(|k| (k, None));
    }

    if let Some(rest) = raw.strip_prefix(ENC_V1_DUAL_PREFIX) {
        if !verification.os_verified {
            return Err("此通行密钥需要先通过系统身份验证（触控 ID / 系统密码）".into());
        }
        let pin = verification
            .pin
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "此通行密钥同时启用了 PIN 保护，请输入通行密钥 PIN".to_string())?;
        let (salt_b64, ct_b64) = rest
            .split_once(':')
            .ok_or_else(|| "Corrupted dual-sealed passkey format".to_string())?;
        let salt = URL_SAFE_NO_PAD
            .decode(salt_b64)
            .map_err(|e| format!("Corrupted passkey salt: {e}"))?;
        let sealed = URL_SAFE_NO_PAD
            .decode(ct_b64)
            .map_err(|e| format!("Corrupted passkey ciphertext: {e}"))?;
        let os_key = read_existing_os_wrap_key(&rec.credential_id)?;
        let pin_key = derive_pin_key(pin, &salt)?;
        let dual_key = combine_dual_key(&os_key, &pin_key);
        let plain = SecretStore::<OsKeyringProvider>::open_bytes(&dual_key, &aad, &sealed)
            .map_err(|_| "通行密钥 PIN 错误，请重试".to_string())?;
        return bytes_to_p256_array(&plain).map(|k| (k, None));
    }

    // Legacy plaintext record: NEVER allow silent unverified signing!
    let upgrade_target = if verification.os_verified {
        if let Some(pin) = verification.pin.filter(|s| !s.is_empty()) {
            validate_passkey_pin(pin, true)?;
            Some(PasskeyProtectionMode::OsAndPin)
        } else {
            Some(PasskeyProtectionMode::OsDeviceAuth)
        }
    } else if let Some(pin) = verification.pin.filter(|s| !s.is_empty()) {
        validate_passkey_pin(pin, true)?;
        Some(PasskeyProtectionMode::PasskeyPin)
    } else {
        return Err(
            "该旧版通行密钥尚未加密保护，请先完成系统身份验证或设置 4 位以上通行密钥 PIN 后再登录"
                .into(),
        );
    };

    let raw_sk = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(raw)
            .map_err(|e| format!("Corrupted passkey private key encoding: {e}"))?,
    );
    bytes_to_p256_array(&raw_sk).map(|k| (k, upgrade_target))
}

fn bytes_to_p256_array(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, String> {
    if bytes.len() != 32 {
        return Err(format!(
            "Invalid P-256 passkey private key length: expected 32 bytes, got {}",
            bytes.len()
        ));
    }
    let mut arr = Zeroizing::new([0u8; 32]);
    arr.copy_from_slice(bytes);
    Ok(arr)
}

/// Generates a CSPRNG P-256 (ES256) WebAuthn credential, seals the private key under `mode`,
/// persists atomically to `<app_root>/global/passkey_keystore.json` (`0o600`), and returns
/// `(LocalPasskeyRecord, register_payload_json)`.
pub fn generate_and_store_protected_p256_credential(
    app_root_dir: &Path,
    server_url: &str,
    user_id: u64,
    username: &str,
    device_name: &str,
    mode: PasskeyProtectionMode,
    pin: Option<&str>,
) -> Result<(LocalPasskeyRecord, serde_json::Value), String> {
    let mut sk_bytes = Zeroizing::new([0u8; 32]);
    let signing_key = loop {
        getrandom::getrandom(sk_bytes.as_mut())
            .map_err(|e| format!("OS CSPRNG unavailable for passkey generation: {e}"))?;
        if let Ok(key) = SigningKey::from_bytes(sk_bytes.as_slice().into()) {
            break key;
        }
    };
    let verifying_key = signing_key.verifying_key();
    let sec1_uncompressed = verifying_key.to_encoded_point(false);
    let public_key_b64 = URL_SAFE_NO_PAD.encode(sec1_uncompressed.as_bytes());

    let mut cid_rand = [0u8; 16];
    getrandom::getrandom(&mut cid_rand)
        .map_err(|e| format!("OS CSPRNG unavailable for credential_id: {e}"))?;
    let credential_id = format!("pk_{}", URL_SAFE_NO_PAD.encode(cid_rand));
    let norm_server = normalize_server_key(server_url);

    let mut raw_sk_arr = Zeroizing::new([0u8; 32]);
    raw_sk_arr.copy_from_slice(signing_key.to_bytes().as_slice());
    let sealed_private = seal_private_key(&raw_sk_arr, &credential_id, &norm_server, mode, pin)?;
    let now_ms = chrono::Utc::now().timestamp_millis();

    let clean_name = device_name.trim();
    let final_name = if clean_name.is_empty() {
        default_device_passkey_name(true)
    } else {
        clean_name.to_string()
    };

    let rec = LocalPasskeyRecord {
        credential_id: credential_id.clone(),
        server_url: norm_server,
        user_id,
        username: username.trim().to_string(),
        device_name: final_name,
        algorithm: "ES256".to_string(),
        private_key_b64: sealed_private,
        public_key_b64: public_key_b64.clone(),
        sign_count: 0,
        created_at_ms: now_ms,
    };

    let mut ks = load_keystore_file(app_root_dir);
    ks.records.retain(|r| r.credential_id != rec.credential_id);
    ks.records.push(rec.clone());
    ks.metadata.insert(
        rec.credential_id.clone(),
        LocalPasskeyMeta {
            last_used_at_ms: 0,
            upgraded_at_ms: now_ms,
        },
    );
    save_keystore_file(app_root_dir, &ks)?;

    let register_body = serde_json::json!({
        "credential_id": credential_id,
        "public_key": public_key_b64,
        "device_name": rec.device_name,
    });
    Ok((rec, register_body))
}

/// Legacy convenience wrapper kept for compatibility; seals via OS Keyring when available.
pub fn generate_and_store_p256_credential(
    app_root_dir: &Path,
    server_url: &str,
    user_id: u64,
    username: &str,
    device_name: &str,
) -> Result<(LocalPasskeyRecord, serde_json::Value), String> {
    generate_and_store_protected_p256_credential(
        app_root_dir,
        server_url,
        user_id,
        username,
        device_name,
        PasskeyProtectionMode::OsDeviceAuth,
        None,
    )
}

/// Upgrades a `LegacyUnprotected` local passkey in-place to encrypted storage (`OsDeviceAuth`, `PasskeyPin`, or `OsAndPin`).
pub fn upgrade_legacy_credential_protection(
    app_root_dir: &Path,
    credential_id: &str,
    target_mode: PasskeyProtectionMode,
    os_verified: bool,
    pin: Option<&str>,
) -> Result<PasskeyProtectionMode, String> {
    if target_mode.is_legacy() {
        return Err("目标保护模式不能为未加密旧版格式".into());
    }
    if target_mode.requires_os_auth() && !os_verified {
        return Err("升级至系统验证保护模式前必须完成一次系统身份验证".into());
    }
    let mut ks = load_keystore_file(app_root_dir);
    let Some(idx) = ks
        .records
        .iter()
        .position(|r| r.credential_id == credential_id)
    else {
        return Err("本机未找到对应的通行密钥".into());
    };
    if !ks.records[idx].protection_mode().is_legacy() {
        return Ok(ks.records[idx].protection_mode());
    }
    let raw_sk = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(ks.records[idx].private_key_b64.trim())
            .map_err(|e| format!("Corrupted passkey private key encoding: {e}"))?,
    );
    let sk_arr = bytes_to_p256_array(&raw_sk)?;
    let _ = SigningKey::from_bytes(sk_arr.as_slice().into())
        .map_err(|e| format!("Invalid P-256 passkey private key: {e}"))?;

    let sealed = seal_private_key(
        &sk_arr,
        &ks.records[idx].credential_id,
        &ks.records[idx].server_url,
        target_mode,
        pin,
    )?;
    ks.records[idx].private_key_b64.zeroize();
    ks.records[idx].private_key_b64 = sealed;
    let now_ms = chrono::Utc::now().timestamp_millis();
    ks.metadata
        .entry(credential_id.to_string())
        .or_default()
        .upgraded_at_ms = now_ms;
    save_keystore_file(app_root_dir, &ks)?;
    Ok(target_mode)
}

pub fn rename_local_credential(
    app_root_dir: &Path,
    credential_id: &str,
    new_device_name: &str,
) -> Result<bool, String> {
    let trimmed = new_device_name.trim();
    if trimmed.is_empty() {
        return Err("通行密钥名称不能为空".into());
    }
    let mut ks = load_keystore_file(app_root_dir);
    if let Some(rec) = ks
        .records
        .iter_mut()
        .find(|r| r.credential_id == credential_id)
    {
        rec.device_name = trimmed.to_string();
        save_keystore_file(app_root_dir, &ks)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn remove_local_credential(app_root_dir: &Path, credential_id: &str) -> Result<bool, String> {
    let mut ks = load_keystore_file(app_root_dir);
    let before = ks.records.len();
    ks.records.retain(|r| r.credential_id != credential_id);
    ks.metadata.remove(credential_id);
    let _ = passkey_keyring_store().delete_primary_secret(&keyring_account_for(credential_id));
    if ks.records.len() < before {
        save_keystore_file(app_root_dir, &ks)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn list_local_credentials_for_server(
    app_root_dir: &Path,
    server_url: &str,
) -> Vec<LocalPasskeyRecord> {
    let norm = normalize_server_key(server_url);
    let mut list: Vec<LocalPasskeyRecord> = load_keystore_file(app_root_dir)
        .records
        .into_iter()
        .filter(|r| r.server_url == norm)
        .collect();
    list.sort_by_key(|r| std::cmp::Reverse(r.created_at_ms));
    list
}

pub fn local_credential_metadata_map(
    app_root_dir: &Path,
    server_url: &str,
) -> HashMap<String, (PasskeyProtectionMode, LocalPasskeyMeta)> {
    let norm = normalize_server_key(server_url);
    let ks = load_keystore_file(app_root_dir);
    let mut out = HashMap::new();
    for rec in &ks.records {
        if rec.server_url == norm {
            let meta = ks
                .metadata
                .get(&rec.credential_id)
                .cloned()
                .unwrap_or_default();
            out.insert(rec.credential_id.clone(), (rec.protection_mode(), meta));
        }
    }
    out
}

pub fn find_local_credential_for_login(
    app_root_dir: &Path,
    server_url: &str,
    username_hint: Option<&str>,
) -> Option<LocalPasskeyRecord> {
    let matches = list_local_credentials_for_server(app_root_dir, server_url);
    if matches.is_empty() {
        return None;
    }
    if let Some(hint) = username_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(exact) = matches
            .iter()
            .find(|r| r.username.eq_ignore_ascii_case(hint))
        {
            return Some(exact.clone());
        }
    }
    matches.into_iter().next()
}

pub fn find_local_credential_by_id(
    app_root_dir: &Path,
    server_url: &str,
    credential_id: &str,
) -> Option<LocalPasskeyRecord> {
    let norm = normalize_server_key(server_url);
    load_keystore_file(app_root_dir)
        .records
        .into_iter()
        .find(|r| r.server_url == norm && r.credential_id == credential_id)
}

fn build_webauthn_assertion(
    signing_key: &SigningKey,
    credential_id: &str,
    challenge: &str,
    rp_id: &str,
    sign_count: u32,
    user_verified: bool,
) -> serde_json::Value {
    let rp = rp_id.trim();
    let origin = if rp.eq_ignore_ascii_case("localhost") || rp == "127.0.0.1" {
        format!("http://{}", rp)
    } else {
        format!("https://{}", rp)
    };
    let client_data_json_bytes = serde_json::json!({
        "type": "webauthn.get",
        "challenge": challenge.trim(),
        "origin": origin,
    })
    .to_string()
    .into_bytes();

    let mut authenticator_data = Vec::with_capacity(37);
    authenticator_data.extend_from_slice(&Sha256::digest(rp.as_bytes()));
    let flags = if user_verified { 0x05u8 } else { 0x01u8 }; // UP (0x01) | UV (0x04)
    authenticator_data.push(flags);
    authenticator_data.extend_from_slice(&sign_count.to_be_bytes());

    let client_data_hash = Sha256::digest(&client_data_json_bytes);
    let mut signed_data = Vec::with_capacity(authenticator_data.len() + 32);
    signed_data.extend_from_slice(&authenticator_data);
    signed_data.extend_from_slice(&client_data_hash);

    let signature: p256::ecdsa::Signature = signing_key.sign(&signed_data);
    let sig_der = signature.to_der();

    serde_json::json!({
        "challenge": challenge.trim(),
        "credential_id": credential_id,
        "client_data_json": URL_SAFE_NO_PAD.encode(&client_data_json_bytes),
        "authenticator_data": URL_SAFE_NO_PAD.encode(&authenticator_data),
        "signature": URL_SAFE_NO_PAD.encode(sig_der.as_bytes()),
    })
}

/// Signs a genuine WebAuthn Level 2 assertion ONLY after enforcing user verification (`os_verified`
/// and/or Passkey PIN according to the credential's [`PasskeyProtectionMode`]).
///
/// If the credential is a legacy plaintext record and user verification succeeded, it is
/// transparently sealed into encrypted format on disk.
pub fn sign_webauthn_assertion_verified(
    app_root_dir: &Path,
    credential_id: &str,
    challenge: &str,
    rp_id: &str,
    verification: PasskeyVerificationInput<'_>,
) -> Result<serde_json::Value, String> {
    let rp = rp_id.trim();
    if rp.is_empty() || challenge.trim().is_empty() {
        return Err("Missing rp_id or challenge for WebAuthn assertion".into());
    }
    let mut ks = load_keystore_file(app_root_dir);
    let Some(idx) = ks
        .records
        .iter()
        .position(|r| r.credential_id == credential_id)
    else {
        return Err("本机未找到该通行密钥的私钥".into());
    };

    let (sk_arr, legacy_upgrade_mode) = unseal_raw_p256_bytes(&ks.records[idx], verification)?;
    let signing_key = SigningKey::from_bytes(sk_arr.as_slice().into())
        .map_err(|e| format!("Invalid P-256 passkey private key: {e}"))?;

    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Some(target_mode) = legacy_upgrade_mode {
        if let Ok(sealed) = seal_private_key(
            &sk_arr,
            &ks.records[idx].credential_id,
            &ks.records[idx].server_url,
            target_mode,
            verification.pin,
        ) {
            ks.records[idx].private_key_b64.zeroize();
            ks.records[idx].private_key_b64 = sealed;
            ks.metadata
                .entry(credential_id.to_string())
                .or_default()
                .upgraded_at_ms = now_ms;
        }
    }

    let next_sign_count = ks.records[idx].sign_count.saturating_add(1);
    ks.records[idx].sign_count = next_sign_count;
    ks.metadata
        .entry(credential_id.to_string())
        .or_default()
        .last_used_at_ms = now_ms;
    save_keystore_file(app_root_dir, &ks)?;

    Ok(build_webauthn_assertion(
        &signing_key,
        credential_id,
        challenge,
        rp,
        next_sign_count,
        true,
    ))
}

/// Low-level raw-key assertion helper retained strictly for legacy unit-test compatibility.
/// Production login flows MUST call [`sign_webauthn_assertion_verified`] after user verification;
/// protected (`enc:v1:*`) credentials are explicitly rejected by this unverified entry point.
pub fn sign_webauthn_assertion(
    app_root_dir: &Path,
    credential_id: &str,
    challenge: &str,
    rp_id: &str,
) -> Result<serde_json::Value, String> {
    let rp = rp_id.trim();
    if rp.is_empty() || challenge.trim().is_empty() {
        return Err("Missing rp_id or challenge for WebAuthn assertion".into());
    }
    let mut ks = load_keystore_file(app_root_dir);
    let Some(idx) = ks
        .records
        .iter()
        .position(|r| r.credential_id == credential_id)
    else {
        return Err("Local passkey private key not found on this device".into());
    };
    if !ks.records[idx].protection_mode().is_legacy() {
        return Err(
            "Protected passkey requires user verification via sign_webauthn_assertion_verified"
                .into(),
        );
    }

    let raw_sk = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(ks.records[idx].private_key_b64.trim())
            .map_err(|e| format!("Corrupted passkey private key encoding: {e}"))?,
    );
    let sk_arr = bytes_to_p256_array(&raw_sk)?;
    let signing_key = SigningKey::from_bytes(sk_arr.as_slice().into())
        .map_err(|e| format!("Invalid P-256 passkey private key: {e}"))?;

    let next_sign_count = ks.records[idx].sign_count.saturating_add(1);
    ks.records[idx].sign_count = next_sign_count;
    save_keystore_file(app_root_dir, &ks)?;

    Ok(build_webauthn_assertion(
        &signing_key,
        credential_id,
        challenge,
        rp,
        next_sign_count,
        false,
    ))
}
