//! Genuine cross-platform local WebAuthn ES256 (P-256) Passkey authenticator and 0o600 keystore.
//!
//! Stores per-credential P-256 keypairs atomically at `<app_root>/global/passkey_keystore.json`
//! (normalized via `AccountStorageLayout`) and generates real FIDO2 / WebAuthn Level 2 assertions
//! matching `gpui_telegram_server::auth::passkey_service::PasskeyService::verify_assertion_crypto`.

use std::fs;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::views::app_shell::account_isolation::AccountStorageLayout;

pub const PASSKEY_KEYSTORE_FILENAME: &str = "passkey_keystore.json";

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

impl std::fmt::Debug for LocalPasskeyRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPasskeyRecord")
            .field("credential_id", &self.credential_id)
            .field("server_url", &self.server_url)
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("device_name", &self.device_name)
            .field("algorithm", &self.algorithm)
            .field("private_key_b64", &"[REDACTED]")
            .field("sign_count", &self.sign_count)
            .finish()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PasskeyKeystoreFile {
    #[serde(default)]
    records: Vec<LocalPasskeyRecord>,
}

pub fn normalize_server_key(server_url: &str) -> String {
    server_url.trim().trim_end_matches('/').to_ascii_lowercase()
}

pub fn keystore_path(app_root_dir: &Path) -> PathBuf {
    AccountStorageLayout::new(app_root_dir)
        .global_dir()
        .join(PASSKEY_KEYSTORE_FILENAME)
}

fn load_keystore_records(app_root_dir: &Path) -> Vec<LocalPasskeyRecord> {
    let path = keystore_path(app_root_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<PasskeyKeystoreFile>(&raw)
        .map(|f| f.records)
        .unwrap_or_default()
}

fn save_keystore_records(app_root_dir: &Path, records: &[LocalPasskeyRecord]) -> Result<(), String> {
    let layout = AccountStorageLayout::new(app_root_dir);
    let global_dir = layout.ensure_global_dir();
    let final_path = global_dir.join(PASSKEY_KEYSTORE_FILENAME);
    let tmp_path = global_dir.join(format!(
        ".passkey_keystore.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let payload = Zeroizing::new(
        serde_json::to_string_pretty(&PasskeyKeystoreFile {
            records: records.to_vec(),
        })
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

/// Generates a genuine CSPRNG P-256 (ES256) WebAuthn credential, persists it to `<app_root>/global/passkey_keystore.json`
/// with `0o600` permissions, and returns `(LocalPasskeyRecord, register_payload_json)`.
pub fn generate_and_store_p256_credential(
    app_root_dir: &Path,
    server_url: &str,
    user_id: u64,
    username: &str,
    device_name: &str,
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
    // 65-byte uncompressed SEC1 point (0x04 || X || Y) accepted by PasskeyService::parse_public_key
    let sec1_uncompressed = verifying_key.to_encoded_point(false);
    let public_key_b64 = URL_SAFE_NO_PAD.encode(sec1_uncompressed.as_bytes());
    let private_key_b64 = URL_SAFE_NO_PAD.encode(signing_key.to_bytes().as_slice());

    let mut cid_rand = [0u8; 16];
    getrandom::getrandom(&mut cid_rand)
        .map_err(|e| format!("OS CSPRNG unavailable for credential_id: {e}"))?;
    let credential_id = format!("pk_{}", URL_SAFE_NO_PAD.encode(cid_rand));
    let now_ms = chrono::Utc::now().timestamp_millis();

    let rec = LocalPasskeyRecord {
        credential_id: credential_id.clone(),
        server_url: normalize_server_key(server_url),
        user_id,
        username: username.trim().to_string(),
        device_name: device_name.trim().to_string(),
        algorithm: "ES256".to_string(),
        private_key_b64,
        public_key_b64: public_key_b64.clone(),
        sign_count: 0,
        created_at_ms: now_ms,
    };

    let mut records = load_keystore_records(app_root_dir);
    records.retain(|r| r.credential_id != rec.credential_id);
    records.push(rec.clone());
    save_keystore_records(app_root_dir, &records)?;

    let register_body = serde_json::json!({
        "credential_id": credential_id,
        "public_key": public_key_b64,
        "device_name": rec.device_name,
    });
    Ok((rec, register_body))
}

pub fn remove_local_credential(app_root_dir: &Path, credential_id: &str) -> Result<bool, String> {
    let mut records = load_keystore_records(app_root_dir);
    let before = records.len();
    records.retain(|r| r.credential_id != credential_id);
    if records.len() < before {
        save_keystore_records(app_root_dir, &records)?;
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
    load_keystore_records(app_root_dir)
        .into_iter()
        .filter(|r| r.server_url == norm)
        .collect()
}

pub fn find_local_credential_for_login(
    app_root_dir: &Path,
    server_url: &str,
    username_hint: Option<&str>,
) -> Option<LocalPasskeyRecord> {
    let mut matches = list_local_credentials_for_server(app_root_dir, server_url);
    if matches.is_empty() {
        return None;
    }
    matches.sort_by_key(|r| std::cmp::Reverse(r.created_at_ms));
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

/// Signs a genuine WebAuthn Level 2 assertion for `challenge` & `rp_id`, monotonically incrementing
/// and persisting `sign_count` atomically in `passkey_keystore.json`.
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
    let mut records = load_keystore_records(app_root_dir);
    let Some(idx) = records.iter().position(|r| r.credential_id == credential_id) else {
        return Err("Local passkey private key not found on this device".into());
    };

    let raw_sk = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(records[idx].private_key_b64.trim())
            .map_err(|e| format!("Corrupted passkey private key encoding: {e}"))?,
    );
    if raw_sk.len() != 32 {
        return Err(format!(
            "Invalid P-256 passkey private key length: expected 32 bytes, got {}",
            raw_sk.len()
        ));
    }
    let signing_key = SigningKey::from_bytes(raw_sk.as_slice().into())
        .map_err(|e| format!("Invalid P-256 passkey private key: {e}"))?;

    let next_sign_count = records[idx].sign_count.saturating_add(1);
    records[idx].sign_count = next_sign_count;
    save_keystore_records(app_root_dir, &records)?;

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
    authenticator_data.push(0x05u8); // UP (0x01) | UV (0x04)
    authenticator_data.extend_from_slice(&next_sign_count.to_be_bytes());

    let client_data_hash = Sha256::digest(&client_data_json_bytes);
    let mut signed_data = Vec::with_capacity(authenticator_data.len() + 32);
    signed_data.extend_from_slice(&authenticator_data);
    signed_data.extend_from_slice(&client_data_hash);

    let signature: p256::ecdsa::Signature = signing_key.sign(&signed_data);
    let sig_der = signature.to_der();

    Ok(serde_json::json!({
        "challenge": challenge.trim(),
        "credential_id": credential_id,
        "client_data_json": URL_SAFE_NO_PAD.encode(&client_data_json_bytes),
        "authenticator_data": URL_SAFE_NO_PAD.encode(&authenticator_data),
        "signature": URL_SAFE_NO_PAD.encode(sig_der.as_bytes()),
    }))
}
