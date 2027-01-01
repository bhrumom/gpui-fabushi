#![forbid(unsafe_code)]

//! Stage 1 `VaultDeviceKey`, Dual-Factor Serial VMK Sealing/Opening, Recovery v2 Sealing/Opening,
//! `VaultAutoLockManager`, and Legacy `account_key_v1` Scanner & Fresh-VMK Migrator.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use argon2::{Algorithm, Argon2, Params as Argon2Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::e2ee_sync::{
    AccountSyncWrapKey, Argon2KdfParams, EncryptedVaultBlob, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    UnlockedUserVaultKey, UserVaultCategory, UserVaultCrypto, UserVaultKeyEnvelope,
};
use crate::types::BotBrowserError;
use crate::vault::CredentialVault;
use crate::vault_security::*;

const DUAL_FACTOR_PASS_HKDF_SALT: &[u8] = b"fabushi-vault-dual-factor-pass-hkdf-v2";
const DUAL_FACTOR_DEVICE_HKDF_SALT: &[u8] = b"fabushi-vault-dual-factor-device-hkdf-v2";
const RECOVERY_V2_HKDF_SALT: &[u8] = b"fabushi-vault-recovery-hkdf-v2";
const DUAL_FACTOR_INNER_CT_LEN: usize = 12 + 32 + 16;
const DUAL_FACTOR_OUTER_BLOB_LEN: usize = 12 + DUAL_FACTOR_INNER_CT_LEN + 16;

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
        let cloned_key = guard.unlocked_key.clone();
        match cloned_key {
            Some(key) => {
                guard.last_activity_ms = now_ms;
                Ok(key)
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
/// wrapped serially with `dual_factor_v2` (Passphrase Argon2id + local `VaultDeviceKey`).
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

        assert!(
            UserVaultCrypto::unlock_with_passphrase(user_id, pass, &env).is_err(),
            "passphrase alone without local DeviceKey MUST fail to unlock dual_factor_v2"
        );
        assert!(
            UserVaultCrypto::unlock_with_dual_factor(user_id, pass, &other_dev_key, &env).is_err(),
            "wrong DeviceKey with valid passphrase MUST fail"
        );
        assert!(
            UserVaultCrypto::unlock_with_dual_factor(user_id, "WrongPass!", &dev_key, &env)
                .is_err(),
            "valid DeviceKey with wrong passphrase MUST fail"
        );

        let reloaded_dev = VaultDeviceKey::load_from_file(&dev_path)
            .expect("load device key")
            .expect("present");
        let unlocked =
            UserVaultCrypto::unlock_with_dual_factor(user_id, pass, &reloaded_dev, &env)
                .expect("dual-factor unlock");
        assert_eq!(unlocked.as_bytes(), vmk.as_bytes());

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
                &local_only_cred.meta.credential_id,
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
