use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::UserId;
use p256::ecdsa::signature::Verifier as _;
use p256::pkcs8::DecodePublicKey as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyChallenge {
    pub challenge: String,
    pub rp_id: String,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<UserId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyVerifyRequest {
    pub challenge: String,
    pub credential_id: String,
    #[serde(default)]
    pub client_data_json: String,
    #[serde(default)]
    pub authenticator_data: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<UserId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedPasskeyAssertion {
    pub new_sign_count: u32,
    pub user_verified: bool,
}

#[derive(Debug, Clone)]
pub enum PasskeyPublicKey {
    P256(p256::ecdsa::VerifyingKey),
    Ed25519(ed25519_dalek::VerifyingKey),
}

#[derive(Debug, Deserialize)]
struct CollectedClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

#[derive(Debug, Default, Clone)]
pub struct PasskeyService;

impl PasskeyService {
    /// Generate a CSPRNG WebAuthn challenge bound to a specific Relying Party ID.
    pub fn generate_challenge_for_rp(user_id: Option<UserId>, rp_id: &str) -> PasskeyChallenge {
        let mut buf = [0u8; 32];
        if getrandom::getrandom(&mut buf).is_err() {
            let fallback = format!(
                "{}:{}:{}",
                user_id.map(|u| u.to_string()).unwrap_or_else(|| "anon".into()),
                Uuid::new_v4(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
            );
            buf.copy_from_slice(&Sha256::digest(fallback.as_bytes()));
        }
        let challenge = URL_SAFE_NO_PAD.encode(buf);
        let rp = rp_id.trim();
        PasskeyChallenge {
            challenge,
            rp_id: if rp.is_empty() {
                crate::config::DEFAULT_WEBAUTHN_RP_ID.into()
            } else {
                rp.to_string()
            },
            timeout_ms: 60_000,
            user_id,
        }
    }

    /// Generate a cryptographic challenge using the default self-hosted RP ID.
    pub fn generate_challenge(user_id: Option<UserId>) -> PasskeyChallenge {
        Self::generate_challenge_for_rp(user_id, crate::config::DEFAULT_WEBAUTHN_RP_ID)
    }

    /// Parse a WebAuthn public key in JWK JSON, PEM SPKI, COSE_Key CBOR, DER SPKI,
    /// raw P-256 (SEC1 65B/33B or 64B X||Y), or raw Ed25519 (32B) format.
    pub fn parse_public_key(encoded: &str) -> Result<PasskeyPublicKey> {
        let trimmed = encoded.trim();
        if trimmed.is_empty() {
            return Err(TelegramError::Validation(
                "Passkey public key cannot be empty".into(),
            ));
        }

        // 1. JWK JSON
        if trimmed.starts_with('{') {
            return parse_jwk_public_key(trimmed);
        }

        // 2. PEM SPKI
        if trimmed.starts_with("-----BEGIN") {
            let body: String = trimmed
                .lines()
                .filter(|l| !l.trim().starts_with("-----"))
                .map(str::trim)
                .collect();
            let der = STANDARD
                .decode(&body)
                .or_else(|_| STANDARD_NO_PAD.decode(&body))
                .map_err(|_| TelegramError::Validation("Invalid PEM public key base64".into()))?;
            return parse_binary_public_key(&der);
        }

        // 3. Base64url / Base64 / Hex binary wire encoding
        let bytes = decode_flexible_bytes(trimmed)?;
        parse_binary_public_key(&bytes)
    }

    /// Full FIDO2 / WebAuthn Level 2 cryptographic assertion verification.
    pub fn verify_assertion_crypto(
        req: &PasskeyVerifyRequest,
        stored_public_key: &str,
        stored_sign_count: u32,
        expected_challenge: &str,
        expected_rp_id: &str,
        allowed_origin: Option<&str>,
    ) -> Result<VerifiedPasskeyAssertion> {
        let expected_challenge = expected_challenge.trim();
        let expected_rp_id = expected_rp_id.trim();
        if expected_challenge.is_empty() || req.challenge.trim().is_empty() {
            return Err(TelegramError::Validation(
                "Passkey challenge cannot be empty".into(),
            ));
        }
        if req.credential_id.trim().is_empty()
            || req.client_data_json.trim().is_empty()
            || req.authenticator_data.trim().is_empty()
            || req.signature.trim().is_empty()
        {
            return Err(TelegramError::Validation(
                "Passkey assertion is missing required fields".into(),
            ));
        }
        if expected_rp_id.is_empty() {
            return Err(TelegramError::Validation("WebAuthn RP ID is empty".into()));
        }

        // 1. Decode and validate clientDataJSON (preserving exact wire bytes for hashing)
        let cd_trimmed = req.client_data_json.trim();
        let client_data_bytes = if cd_trimmed.starts_with('{') {
            cd_trimmed.as_bytes().to_vec()
        } else {
            decode_flexible_bytes(cd_trimmed)?
        };
        let client_data: CollectedClientData = serde_json::from_slice(&client_data_bytes)
            .map_err(|e| TelegramError::Validation(format!("Invalid clientDataJSON: {e}")))?;

        if client_data.kind != "webauthn.get" {
            return Err(TelegramError::Validation(format!(
                "Invalid WebAuthn ceremony type '{}': expected 'webauthn.get'",
                client_data.kind
            )));
        }

        if !challenges_match_constant_time(&client_data.challenge, expected_challenge) {
            return Err(TelegramError::Validation(
                "WebAuthn clientDataJSON challenge mismatch".into(),
            ));
        }

        validate_webauthn_origin(&client_data.origin, expected_rp_id, allowed_origin)?;

        // 2. Decode and validate authenticatorData
        let auth_data = decode_flexible_bytes(req.authenticator_data.trim())?;
        if auth_data.len() < 37 {
            return Err(TelegramError::Validation(
                "WebAuthn authenticatorData must be at least 37 bytes".into(),
            ));
        }
        let expected_rp_hash = Sha256::digest(expected_rp_id.as_bytes());
        if !bool::from(auth_data[0..32].ct_eq(expected_rp_hash.as_slice())) {
            return Err(TelegramError::Validation(
                "WebAuthn authenticatorData rpIdHash mismatch".into(),
            ));
        }
        let flags = auth_data[32];
        if (flags & 0x01) == 0 {
            return Err(TelegramError::Validation(
                "WebAuthn User Present (UP) flag is not set".into(),
            ));
        }
        let user_verified = (flags & 0x04) != 0;
        let incoming_sign_count =
            u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
        if (stored_sign_count > 0 || incoming_sign_count > 0)
            && incoming_sign_count <= stored_sign_count
        {
            return Err(TelegramError::Validation(
                "Passkey sign_count replay or cloned authenticator detected".into(),
            ));
        }

        // 3. Verify cryptographic signature over authenticatorData || SHA256(clientDataJSON)
        let client_data_hash = Sha256::digest(&client_data_bytes);
        let mut signed_data = Vec::with_capacity(auth_data.len() + 32);
        signed_data.extend_from_slice(&auth_data);
        signed_data.extend_from_slice(&client_data_hash);

        let sig_bytes = decode_flexible_bytes(req.signature.trim())?;
        let pub_key = Self::parse_public_key(stored_public_key)?;
        match pub_key {
            PasskeyPublicKey::P256(vk) => {
                let sig = p256::ecdsa::Signature::from_der(&sig_bytes)
                    .or_else(|_| p256::ecdsa::Signature::from_slice(&sig_bytes))
                    .map_err(|_| {
                        TelegramError::Validation("Malformed P-256 ECDSA signature".into())
                    })?;
                let normalized = sig.normalize_s().unwrap_or(sig);
                vk.verify(&signed_data, &normalized).map_err(|_| {
                    TelegramError::Validation("P-256 WebAuthn signature verification failed".into())
                })?;
            }
            PasskeyPublicKey::Ed25519(vk) => {
                if sig_bytes.len() != 64 {
                    return Err(TelegramError::Validation(
                        "Ed25519 signature must be 64 bytes".into(),
                    ));
                }
                let sig = ed25519_dalek::Signature::from_slice(&sig_bytes).map_err(|_| {
                    TelegramError::Validation("Malformed Ed25519 signature".into())
                })?;
                vk.verify_strict(&signed_data, &sig).map_err(|_| {
                    TelegramError::Validation(
                        "Ed25519 WebAuthn signature verification failed".into(),
                    )
                })?;
            }
        }

        Ok(VerifiedPasskeyAssertion {
            new_sign_count: incoming_sign_count,
            user_verified,
        })
    }
}

fn challenges_match_constant_time(cd_challenge: &str, expected: &str) -> bool {
    let cd = cd_challenge.trim();
    let exp = expected.trim();
    if cd.is_empty() || exp.is_empty() {
        return false;
    }
    if bool::from(cd.as_bytes().ct_eq(exp.as_bytes())) {
        return true;
    }
    if let Ok(decoded_cd) = URL_SAFE_NO_PAD
        .decode(cd)
        .or_else(|_| URL_SAFE.decode(cd))
    {
        if bool::from(decoded_cd.as_slice().ct_eq(exp.as_bytes())) {
            return true;
        }
    }
    false
}

fn validate_webauthn_origin(
    origin_raw: &str,
    expected_rp_id: &str,
    allowed_origin: Option<&str>,
) -> Result<()> {
    let trimmed = origin_raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed)
        .map_err(|e| TelegramError::Validation(format!("Invalid WebAuthn origin '{trimmed}': {e}")))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
    {
        return Err(TelegramError::Validation(
            "WebAuthn origin must not contain credentials, path, query, or fragment".into(),
        ));
    }

    if let Some(allowed) = allowed_origin
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
    {
        if trimmed.eq_ignore_ascii_case(allowed) {
            return Ok(());
        }
    }

    let rp = expected_rp_id.trim().to_ascii_lowercase();
    let host = parsed
        .host_str()
        .ok_or_else(|| TelegramError::Validation("WebAuthn origin missing host".into()))?
        .to_ascii_lowercase();

    match parsed.scheme() {
        "https" => {
            if host == rp || host.ends_with(&format!(".{rp}")) {
                Ok(())
            } else {
                Err(TelegramError::Validation(format!(
                    "WebAuthn origin host '{host}' does not match RP ID '{rp}'"
                )))
            }
        }
        "http" if (rp == "localhost" || rp == "127.0.0.1") && host == rp => Ok(()),
        other => Err(TelegramError::Validation(format!(
            "Disallowed WebAuthn origin scheme '{other}' for RP ID '{rp}'"
        ))),
    }
}

fn decode_flexible_bytes(encoded: &str) -> Result<Vec<u8>> {
    let s = encoded.trim();
    if s.is_empty() {
        return Err(TelegramError::Validation("Encoded byte field is empty".into()));
    }
    if let Ok(b) = URL_SAFE_NO_PAD.decode(s) {
        return Ok(b);
    }
    if let Ok(b) = URL_SAFE.decode(s) {
        return Ok(b);
    }
    if let Ok(b) = STANDARD.decode(s) {
        return Ok(b);
    }
    if let Ok(b) = STANDARD_NO_PAD.decode(s) {
        return Ok(b);
    }
    if s.len() % 2 == 0 && s.bytes().all(|c| c.is_ascii_hexdigit()) {
        let mut out = Vec::with_capacity(s.len() / 2);
        let bytes = s.as_bytes();
        for i in (0..bytes.len()).step_by(2) {
            let pair = std::str::from_utf8(&bytes[i..i + 2]).unwrap_or("");
            if let Ok(val) = u8::from_str_radix(pair, 16) {
                out.push(val);
            } else {
                return Err(TelegramError::Validation("Invalid hex encoding".into()));
            }
        }
        return Ok(out);
    }
    Err(TelegramError::Validation(
        "Field is neither valid base64url, base64, nor hex".into(),
    ))
}

fn parse_jwk_public_key(json_str: &str) -> Result<PasskeyPublicKey> {
    let val: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|e| TelegramError::Validation(format!("Invalid JWK JSON: {e}")))?;
    let kty = val.get("kty").and_then(|v| v.as_str()).unwrap_or("");
    let crv = val.get("crv").and_then(|v| v.as_str()).unwrap_or("");
    match (kty, crv) {
        ("EC", "P-256") => {
            let x_str = val
                .get("x")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TelegramError::Validation("JWK EC key missing x".into()))?;
            let y_str = val
                .get("y")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TelegramError::Validation("JWK EC key missing y".into()))?;
            let x = decode_flexible_bytes(x_str)?;
            let y = decode_flexible_bytes(y_str)?;
            if x.len() != 32 || y.len() != 32 {
                return Err(TelegramError::Validation(
                    "JWK P-256 x and y coordinates must be 32 bytes each".into(),
                ));
            }
            let mut sec1 = [0u8; 65];
            sec1[0] = 0x04;
            sec1[1..33].copy_from_slice(&x);
            sec1[33..65].copy_from_slice(&y);
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1)
                .map_err(|e| TelegramError::Validation(format!("Invalid P-256 JWK point: {e}")))?;
            Ok(PasskeyPublicKey::P256(vk))
        }
        ("OKP", "Ed25519") => {
            let x_str = val
                .get("x")
                .and_then(|v| v.as_str())
                .ok_or_else(|| TelegramError::Validation("JWK OKP key missing x".into()))?;
            let x = decode_flexible_bytes(x_str)?;
            let arr: [u8; 32] = x.try_into().map_err(|_| {
                TelegramError::Validation("JWK Ed25519 x coordinate must be 32 bytes".into())
            })?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
                .map_err(|e| TelegramError::Validation(format!("Invalid Ed25519 JWK key: {e}")))?;
            Ok(PasskeyPublicKey::Ed25519(vk))
        }
        _ => Err(TelegramError::Validation(format!(
            "Unsupported JWK kty='{kty}', crv='{crv}' (expected EC/P-256 or OKP/Ed25519)"
        ))),
    }
}

fn parse_binary_public_key(bytes: &[u8]) -> Result<PasskeyPublicKey> {
    if bytes.is_empty() {
        return Err(TelegramError::Validation("Public key bytes are empty".into()));
    }

    // 1. COSE_Key CBOR map (major type 5: top 3 bits == 0b101 => 0xa0..=0xbf)
    if (bytes[0] & 0xe0) == 0xa0 {
        if let Ok(key) = parse_cose_key_cbor(bytes) {
            return Ok(key);
        }
    }

    // 2. Ed25519 DER SPKI (44 bytes with OID 1.3.101.112 prefix)
    const ED25519_SPKI_PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    if bytes.len() == 44 && bytes[..12] == ED25519_SPKI_PREFIX {
        let arr: [u8; 32] = bytes[12..44].try_into().unwrap();
        let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
            .map_err(|e| TelegramError::Validation(format!("Invalid Ed25519 SPKI key: {e}")))?;
        return Ok(PasskeyPublicKey::Ed25519(vk));
    }

    // 3. P-256 DER SPKI
    if let Ok(vk) = p256::ecdsa::VerifyingKey::from_public_key_der(bytes) {
        return Ok(PasskeyPublicKey::P256(vk));
    }

    // 4. Raw SEC1 P-256 (65B uncompressed 0x04||X||Y or 33B compressed 0x02/0x03||X)
    if (bytes.len() == 65 && bytes[0] == 0x04)
        || (bytes.len() == 33 && (bytes[0] == 0x02 || bytes[0] == 0x03))
    {
        let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(bytes)
            .map_err(|e| TelegramError::Validation(format!("Invalid SEC1 P-256 key: {e}")))?;
        return Ok(PasskeyPublicKey::P256(vk));
    }

    // 5. Raw 64B P-256 X||Y
    if bytes.len() == 64 {
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        sec1[1..65].copy_from_slice(bytes);
        let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1)
            .map_err(|e| TelegramError::Validation(format!("Invalid 64B raw P-256 key: {e}")))?;
        return Ok(PasskeyPublicKey::P256(vk));
    }

    // 6. Raw 32B Ed25519
    if bytes.len() == 32 {
        let arr: [u8; 32] = bytes.try_into().unwrap();
        let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
            .map_err(|e| TelegramError::Validation(format!("Invalid 32B Ed25519 key: {e}")))?;
        return Ok(PasskeyPublicKey::Ed25519(vk));
    }

    Err(TelegramError::Validation(format!(
        "Unsupported public key format ({} bytes)",
        bytes.len()
    )))
}

enum CborVal<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    Other,
}

fn cbor_read_len(data: &[u8], pos: &mut usize, ai: u8) -> Result<usize> {
    let val: u64 = match ai {
        0..=23 => ai as u64,
        24 => {
            if *pos + 1 > data.len() {
                return Err(TelegramError::Validation("Truncated CBOR 1-byte length".into()));
            }
            let v = data[*pos] as u64;
            *pos += 1;
            v
        }
        25 => {
            if *pos + 2 > data.len() {
                return Err(TelegramError::Validation("Truncated CBOR 2-byte length".into()));
            }
            let v = u16::from_be_bytes([data[*pos], data[*pos + 1]]) as u64;
            *pos += 2;
            v
        }
        26 => {
            if *pos + 4 > data.len() {
                return Err(TelegramError::Validation("Truncated CBOR 4-byte length".into()));
            }
            let v = u32::from_be_bytes([
                data[*pos],
                data[*pos + 1],
                data[*pos + 2],
                data[*pos + 3],
            ]) as u64;
            *pos += 4;
            v
        }
        _ => {
            return Err(TelegramError::Validation(
                "Unsupported CBOR additional info length".into(),
            ))
        }
    };
    usize::try_from(val).map_err(|_| TelegramError::Validation("CBOR length overflow".into()))
}

fn cbor_read_item<'a>(data: &'a [u8], pos: &mut usize, depth: u8) -> Result<CborVal<'a>> {
    if depth > 8 || *pos >= data.len() {
        return Err(TelegramError::Validation("Malformed or deeply nested CBOR".into()));
    }
    let head = data[*pos];
    *pos += 1;
    let major = head >> 5;
    let ai = head & 0x1f;
    match major {
        0 => {
            let n = cbor_read_len(data, pos, ai)?;
            Ok(CborVal::Int(n as i64))
        }
        1 => {
            let n = cbor_read_len(data, pos, ai)?;
            Ok(CborVal::Int(-1 - (n as i64)))
        }
        2 => {
            let len = cbor_read_len(data, pos, ai)?;
            if *pos + len > data.len() {
                return Err(TelegramError::Validation("Truncated CBOR byte string".into()));
            }
            let slice = &data[*pos..*pos + len];
            *pos += len;
            Ok(CborVal::Bytes(slice))
        }
        3 => {
            let len = cbor_read_len(data, pos, ai)?;
            if *pos + len > data.len() {
                return Err(TelegramError::Validation("Truncated CBOR text string".into()));
            }
            *pos += len;
            Ok(CborVal::Other)
        }
        4 => {
            let count = cbor_read_len(data, pos, ai)?;
            for _ in 0..count {
                let _ = cbor_read_item(data, pos, depth + 1)?;
            }
            Ok(CborVal::Other)
        }
        5 => {
            let count = cbor_read_len(data, pos, ai)?;
            for _ in 0..count {
                let _ = cbor_read_item(data, pos, depth + 1)?;
                let _ = cbor_read_item(data, pos, depth + 1)?;
            }
            Ok(CborVal::Other)
        }
        _ => Err(TelegramError::Validation(
            "Unsupported CBOR major type in COSE_Key".into(),
        )),
    }
}

/// Zero-dependency RFC 8949 / RFC 8152 COSE_Key CBOR map decoder for ES256 (P-256) and EdDSA (Ed25519).
fn parse_cose_key_cbor(bytes: &[u8]) -> Result<PasskeyPublicKey> {
    let mut pos = 0usize;
    let head = *bytes
        .first()
        .ok_or_else(|| TelegramError::Validation("Empty COSE_Key".into()))?;
    if (head >> 5) != 5 {
        return Err(TelegramError::Validation("COSE_Key must be a CBOR map".into()));
    }
    pos += 1;
    let pairs = cbor_read_len(bytes, &mut pos, head & 0x1f)?;

    let mut kty: Option<i64> = None;
    let mut alg: Option<i64> = None;
    let mut crv: Option<i64> = None;
    let mut x: Option<&[u8]> = None;
    let mut y: Option<&[u8]> = None;

    for _ in 0..pairs {
        let key = cbor_read_item(bytes, &mut pos, 0)?;
        let val = cbor_read_item(bytes, &mut pos, 0)?;
        if let CborVal::Int(k) = key {
            match (k, val) {
                (1, CborVal::Int(v)) => kty = Some(v),
                (3, CborVal::Int(v)) => alg = Some(v),
                (-1, CborVal::Int(v)) => crv = Some(v),
                (-2, CborVal::Bytes(b)) => x = Some(b),
                (-3, CborVal::Bytes(b)) => y = Some(b),
                _ => {}
            }
        }
    }

    match (kty, crv) {
        // EC2 (2) / P-256 (1), optional alg ES256 (-7)
        (Some(2), Some(1)) => {
            if let Some(a) = alg {
                if a != -7 {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported COSE EC2 alg {a} (expected -7 ES256)"
                    )));
                }
            }
            let xb = x.ok_or_else(|| TelegramError::Validation("COSE P-256 missing x".into()))?;
            let yb = y.ok_or_else(|| TelegramError::Validation("COSE P-256 missing y".into()))?;
            if xb.len() != 32 || yb.len() != 32 {
                return Err(TelegramError::Validation(
                    "COSE P-256 x and y must be 32 bytes each".into(),
                ));
            }
            let mut sec1 = [0u8; 65];
            sec1[0] = 0x04;
            sec1[1..33].copy_from_slice(xb);
            sec1[33..65].copy_from_slice(yb);
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1)
                .map_err(|e| TelegramError::Validation(format!("Invalid COSE P-256 key: {e}")))?;
            Ok(PasskeyPublicKey::P256(vk))
        }
        // OKP (1) / Ed25519 (6), optional alg EdDSA (-8)
        (Some(1), Some(6)) => {
            if let Some(a) = alg {
                if a != -8 {
                    return Err(TelegramError::Validation(format!(
                        "Unsupported COSE OKP alg {a} (expected -8 EdDSA)"
                    )));
                }
            }
            let xb = x.ok_or_else(|| TelegramError::Validation("COSE Ed25519 missing x".into()))?;
            let arr: [u8; 32] = xb.try_into().map_err(|_| {
                TelegramError::Validation("COSE Ed25519 x must be 32 bytes".into())
            })?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
                .map_err(|e| TelegramError::Validation(format!("Invalid COSE Ed25519 key: {e}")))?;
            Ok(PasskeyPublicKey::Ed25519(vk))
        }
        _ => Err(TelegramError::Validation(format!(
            "Unsupported COSE_Key kty={kty:?} crv={crv:?}"
        ))),
    }
}
