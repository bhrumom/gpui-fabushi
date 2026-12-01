//! Cryptographic persistence helpers: AEAD key encryption at rest, Argon2id password hashing,
//! authentic `did:plc` genesis derivation, and ATProto DID Document builders.

use std::collections::BTreeMap;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use atproto_core::cbor::{DrislValue, to_drisl_cbor};
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::syntax::{Did, DidDocument, Handle, ServiceEndpoint, VerificationMethod};

use crate::config::PdsConfig;
use crate::error::{PdsError, PdsResult};

const KEK_SALT: &[u8] = b"atproto-pds-key-encryption-v1";
const KEK_INFO: &[u8] = b"signing-key-aead";
const CURVE_TAG_K256: u8 = 0x01;
const CURVE_TAG_P256: u8 = 0x02;

fn derive_kek(jwt_secret: &str) -> PdsResult<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(Some(KEK_SALT), jwt_secret.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(KEK_INFO, &mut okm)
        .map_err(|e| PdsError::Internal(format!("HKDF key derivation failed: {e}")))?;
    Ok(okm)
}

/// Encrypts a private ECDSA `SigningKey` at rest using ChaCha20-Poly1305 with a fresh random nonce.
pub fn encrypt_signing_key(key: &SigningKey, jwt_secret: &str) -> PdsResult<Vec<u8>> {
    let mut kek = derive_kek(jwt_secret)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&kek)
        .map_err(|e| PdsError::Internal(format!("AEAD init failed: {e}")))?;
    kek.zeroize();

    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| PdsError::Internal(format!("CSPRNG nonce failure: {e}")))?;

    let curve_tag = match key.curve() {
        KeyCurve::K256 => CURVE_TAG_K256,
        KeyCurve::P256 => CURVE_TAG_P256,
    };
    let mut plaintext = [0u8; 33];
    plaintext[0] = curve_tag;
    let mut scalar = key.to_bytes();
    plaintext[1..].copy_from_slice(&scalar);
    scalar.zeroize();

    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_slice())
        .map_err(|e| PdsError::Internal(format!("signing key encryption failed: {e}")));
    plaintext.zeroize();
    let ciphertext = ciphertext?;

    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypts an encrypted private ECDSA `SigningKey` previously stored by [`encrypt_signing_key`].
pub fn decrypt_signing_key(blob: &[u8], jwt_secret: &str) -> PdsResult<SigningKey> {
    if blob.len() < 12 + 33 + 16 {
        return Err(PdsError::Internal(
            "corrupted encrypted signing key blob".to_owned(),
        ));
    }
    let mut kek = derive_kek(jwt_secret)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&kek)
        .map_err(|e| PdsError::Internal(format!("AEAD init failed: {e}")))?;
    kek.zeroize();

    let nonce = Nonce::from_slice(&blob[..12]);
    let mut plaintext = cipher
        .decrypt(nonce, &blob[12..])
        .map_err(|_| PdsError::Internal("signing key decryption failed".to_owned()))?;
    if plaintext.len() != 33 {
        plaintext.zeroize();
        return Err(PdsError::Internal(
            "unexpected decrypted signing key length".to_owned(),
        ));
    }
    let curve = match plaintext[0] {
        CURVE_TAG_K256 => KeyCurve::K256,
        CURVE_TAG_P256 => KeyCurve::P256,
        other => {
            plaintext.zeroize();
            return Err(PdsError::Internal(format!(
                "unknown signing key curve tag {other:#x}"
            )));
        }
    };
    let res = SigningKey::from_bytes(curve, &plaintext[1..]);
    plaintext.zeroize();
    Ok(res?)
}

/// Hashes a password or app password with Argon2id and a CSPRNG salt.
pub fn hash_password(password: &str) -> PdsResult<String> {
    let mut salt_bytes = [0u8; 16];
    getrandom::getrandom(&mut salt_bytes)
        .map_err(|e| PdsError::Internal(format!("CSPRNG salt failure: {e}")))?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| PdsError::Internal(format!("salt encoding failure: {e}")))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| PdsError::Internal(format!("Argon2 hash failure: {e}")))?;
    Ok(hash.to_string())
}

/// Verifies a plaintext password against a stored Argon2 PHC string.
pub fn verify_password(password: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Generates a random Bluesky-formatted app password (`xxxx-xxxx-xxxx-xxxx`).
pub fn generate_app_password() -> PdsResult<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw)
        .map_err(|e| PdsError::Internal(format!("CSPRNG failure: {e}")))?;
    let mut out = String::with_capacity(19);
    for (idx, b) in raw.iter().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            out.push('-');
        }
        out.push(ALPHABET[(usize::from(*b)) % ALPHABET.len()] as char);
    }
    raw.zeroize();
    Ok(out)
}

/// Generates a random PDS invite code (`<host-prefix>-xxxxx-xxxxx`).
pub fn generate_invite_code(hostname: &str) -> PdsResult<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut raw = [0u8; 10];
    getrandom::getrandom(&mut raw)
        .map_err(|e| PdsError::Internal(format!("CSPRNG failure: {e}")))?;
    let prefix: String = hostname
        .split('.')
        .next()
        .unwrap_or("pds")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    let prefix = if prefix.is_empty() {
        "pds".to_owned()
    } else {
        prefix
    };
    let mut seg1 = String::with_capacity(5);
    let mut seg2 = String::with_capacity(5);
    for &b in &raw[..5] {
        seg1.push(ALPHABET[(usize::from(b)) % ALPHABET.len()] as char);
    }
    for &b in &raw[5..] {
        seg2.push(ALPHABET[(usize::from(b)) % ALPHABET.len()] as char);
    }
    Ok(format!("{prefix}-{seg1}-{seg2}"))
}

/// Derives an authentic `did:plc:<24-base32lower>` identifier from a signed PLC genesis operation.
pub fn generate_plc_did(
    signing_key: &SigningKey,
    rotation_key_hex: Option<&str>,
    handle: &Handle,
    public_url: &str,
) -> PdsResult<Did> {
    let signing_did_key = signing_key.verifying_key().to_did_key();
    let rotation_did_key = if let Some(hex_str) = rotation_key_hex {
        let raw = hex::decode(hex_str)
            .map_err(|e| PdsError::InvalidRequest(format!("invalid rotation key hex: {e}")))?;
        let rot = SigningKey::from_bytes(KeyCurve::K256, &raw)?;
        rot.verifying_key().to_did_key()
    } else {
        signing_did_key.clone()
    };

    let mut vm_map = BTreeMap::new();
    vm_map.insert("atproto".to_owned(), DrislValue::String(signing_did_key));

    let mut pds_svc = BTreeMap::new();
    pds_svc.insert(
        "type".to_owned(),
        DrislValue::String("AtprotoPersonalDataServer".to_owned()),
    );
    pds_svc.insert(
        "endpoint".to_owned(),
        DrislValue::String(public_url.to_owned()),
    );
    let mut services = BTreeMap::new();
    services.insert("atproto_pds".to_owned(), DrislValue::Map(pds_svc));

    let mut op = BTreeMap::new();
    op.insert(
        "type".to_owned(),
        DrislValue::String("plc_operation".to_owned()),
    );
    op.insert(
        "rotationKeys".to_owned(),
        DrislValue::Array(vec![DrislValue::String(rotation_did_key)]),
    );
    op.insert("verificationMethods".to_owned(), DrislValue::Map(vm_map));
    op.insert(
        "alsoKnownAs".to_owned(),
        DrislValue::Array(vec![DrislValue::String(format!(
            "at://{}",
            handle.normalized_str()
        ))]),
    );
    op.insert("services".to_owned(), DrislValue::Map(services));
    op.insert("prev".to_owned(), DrislValue::Null);

    let unsigned = to_drisl_cbor(&DrislValue::Map(op.clone()))?;
    let sig = signing_key.sign(&unsigned);
    let sig_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig);
    op.insert("sig".to_owned(), DrislValue::String(sig_b64));

    let signed_cbor = to_drisl_cbor(&DrislValue::Map(op))?;
    let digest = Sha256::digest(&signed_cbor);
    let encoded = BASE32_NOPAD.encode(&digest).to_ascii_lowercase();
    let did = Did::parse(&format!("did:plc:{}", &encoded[..24]))?;
    Ok(did)
}

/// Builds a W3C / ATProto DID Document for a hosted account.
pub fn build_account_did_document(
    did: &Did,
    handle: &Handle,
    pub_multikey: &str,
    public_url: &str,
) -> DidDocument {
    DidDocument {
        context: vec![
            "https://www.w3.org/ns/did/v1".to_owned(),
            "https://w3id.org/security/multikey/v1".to_owned(),
        ],
        id: did.clone(),
        also_known_as: vec![format!("at://{}", handle.normalized_str())],
        verification_method: vec![VerificationMethod {
            id: format!("{did}#atproto"),
            key_type: "Multikey".to_owned(),
            controller: did.as_str().to_owned(),
            public_key_multibase: Some(pub_multikey.to_owned()),
        }],
        service: vec![ServiceEndpoint {
            id: "#atproto_pds".to_owned(),
            service_type: "AtprotoPersonalDataServer".to_owned(),
            service_endpoint: public_url.trim_end_matches('/').to_owned(),
        }],
    }
}

/// Builds the PDS service's own `/.well-known/did.json` document.
pub fn build_service_did_document(config: &PdsConfig) -> DidDocument {
    DidDocument {
        context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
        id: config.service_did.clone(),
        also_known_as: Vec::new(),
        verification_method: Vec::new(),
        service: vec![ServiceEndpoint {
            id: "#atproto_pds".to_owned(),
            service_type: "AtprotoPersonalDataServer".to_owned(),
            service_endpoint: config.public_url.trim_end_matches('/').to_owned(),
        }],
    }
}
