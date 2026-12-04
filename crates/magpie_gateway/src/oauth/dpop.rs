//! RFC 9449 OAuth 2.0 Demonstrating Proof-of-Possession (DPoP) implementation
//! using P-256 ECDSA (ES256), RFC 7638 JWK thumbprints, HTTP Date clock-skew
//! recovery, and bounded `use_dpop_nonce` / `invalid_dpop_proof` retry loops.

use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime, Utc};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p256::EncodedPoint;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::future::Future;
use url::Url;
use zeroize::Zeroizing;

pub const DPOP_MAX_RETRIES: usize = 2;
pub const DPOP_HEADER_NAME: &str = "DPoP";
pub const DPOP_NONCE_HEADER_NAME: &str = "DPoP-Nonce";
pub const DPOP_TYP: &str = "dpop+jwt";
pub const DPOP_ALG: &str = "ES256";

#[derive(Debug, thiserror::Error)]
pub enum DpopError {
    #[error("random generation failed: {0}")]
    Entropy(String),
    #[error("invalid P-256 key material: {0}")]
    KeyError(String),
    #[error("invalid htu URL: {0}")]
    InvalidHtu(String),
    #[error("invalid DPoP proof format: {0}")]
    InvalidProof(String),
    #[error("DPoP signature verification failed")]
    InvalidSignature,
    #[error("DPoP claim mismatch ({claim}): {detail}")]
    ClaimMismatch { claim: &'static str, detail: String },
    #[error("DPoP request transport error: {0}")]
    Transport(String),
}

/// Public EC P-256 JWK embedded inside a DPoP proof header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpopPublicJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
}

impl DpopPublicJwk {
    /// Computes the exact RFC 7638 JWK SHA-256 thumbprint (base64url no-pad) using
    /// lexicographically sorted required members: `{"crv":"P-256","kty":"EC","x":"...","y":"..."}`.
    pub fn thumbprint(&self) -> String {
        let canonical = format!(
            r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
            self.crv, self.kty, self.x, self.y
        );
        let digest = Sha256::digest(canonical.as_bytes());
        URL_SAFE_NO_PAD.encode(digest)
    }

    /// Reconstructs a `p256::ecdsa::VerifyingKey` from the base64url `x` and `y` coordinates.
    pub fn to_verifying_key(&self) -> Result<VerifyingKey, DpopError> {
        if self.kty != "EC" || self.crv != "P-256" {
            return Err(DpopError::KeyError(format!(
                "unsupported JWK kty/crv: {}/{}",
                self.kty, self.crv
            )));
        }
        let x_bytes = URL_SAFE_NO_PAD
            .decode(self.x.as_bytes())
            .map_err(|e| DpopError::KeyError(format!("invalid JWK x: {e}")))?;
        let y_bytes = URL_SAFE_NO_PAD
            .decode(self.y.as_bytes())
            .map_err(|e| DpopError::KeyError(format!("invalid JWK y: {e}")))?;
        if x_bytes.len() != 32 || y_bytes.len() != 32 {
            return Err(DpopError::KeyError(format!(
                "P-256 coordinates must be 32 bytes each (got {}, {})",
                x_bytes.len(),
                y_bytes.len()
            )));
        }
        let mut sec1 = [0u8; 65];
        sec1[0] = 0x04;
        sec1[1..33].copy_from_slice(&x_bytes);
        sec1[33..65].copy_from_slice(&y_bytes);
        let point = EncodedPoint::from_bytes(sec1)
            .map_err(|e| DpopError::KeyError(format!("invalid SEC1 EC point: {e}")))?;
        VerifyingKey::from_encoded_point(&point)
            .map_err(|e| DpopError::KeyError(format!("invalid P-256 verifying key: {e}")))
    }
}

/// Device-bound P-256 key pair used to sign RFC 9449 DPoP JWT proofs.
#[derive(Clone)]
pub struct DpopKeyPair {
    signing_key: SigningKey,
}

impl std::fmt::Debug for DpopKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DpopKeyPair")
            .field("thumbprint", &self.jwk_thumbprint().unwrap_or_default())
            .finish()
    }
}

impl DpopKeyPair {
    /// Generates a fresh cryptographically random P-256 signing key.
    pub fn generate() -> Result<Self, DpopError> {
        let mut raw = Zeroizing::new([0u8; 32]);
        for _ in 0..16 {
            getrandom::getrandom(&mut *raw)
                .map_err(|e| DpopError::Entropy(format!("getrandom failed: {e}")))?;
            if let Ok(signing_key) = SigningKey::from_slice(&*raw) {
                return Ok(Self { signing_key });
            }
        }
        Err(DpopError::Entropy(
            "failed to sample valid P-256 scalar after 16 attempts".to_string(),
        ))
    }

    pub fn to_pkcs8_der(&self) -> Result<Zeroizing<Vec<u8>>, DpopError> {
        let doc = self
            .signing_key
            .to_pkcs8_der()
            .map_err(|e| DpopError::KeyError(format!("PKCS#8 encode failed: {e}")))?;
        Ok(Zeroizing::new(doc.as_bytes().to_vec()))
    }

    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, DpopError> {
        let signing_key = SigningKey::from_pkcs8_der(der)
            .map_err(|e| DpopError::KeyError(format!("PKCS#8 decode failed: {e}")))?;
        Ok(Self { signing_key })
    }

    pub fn to_pkcs8_b64(&self) -> Result<Zeroizing<String>, DpopError> {
        let der = self.to_pkcs8_der()?;
        Ok(Zeroizing::new(B64_STD.encode(&*der)))
    }

    pub fn from_pkcs8_b64(b64: &str) -> Result<Self, DpopError> {
        let trimmed = b64.trim();
        let bytes = B64_STD
            .decode(trimmed)
            .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
            .map_err(|e| DpopError::KeyError(format!("invalid PKCS#8 base64: {e}")))?;
        let der = Zeroizing::new(bytes);
        Self::from_pkcs8_der(&der)
    }

    pub fn public_jwk(&self) -> Result<DpopPublicJwk, DpopError> {
        let vk = self.signing_key.verifying_key();
        let point = vk.to_encoded_point(false);
        let x = point
            .x()
            .ok_or_else(|| DpopError::KeyError("missing EC x coordinate".to_string()))?;
        let y = point
            .y()
            .ok_or_else(|| DpopError::KeyError("missing EC y coordinate".to_string()))?;
        Ok(DpopPublicJwk {
            kty: "EC".to_string(),
            crv: "P-256".to_string(),
            x: URL_SAFE_NO_PAD.encode(x),
            y: URL_SAFE_NO_PAD.encode(y),
        })
    }

    pub fn jwk_thumbprint(&self) -> Result<String, DpopError> {
        Ok(self.public_jwk()?.thumbprint())
    }

    /// Creates a compact RFC 9449 DPoP proof JWT signed with ES256 (64-byte IEEE P1363 signature).
    pub fn create_proof(
        &self,
        htm: &str,
        htu: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
        iat_override: Option<i64>,
    ) -> Result<String, DpopError> {
        let method = htm.trim().to_ascii_uppercase();
        if method.is_empty() {
            return Err(DpopError::InvalidProof("htm method cannot be empty".to_string()));
        }
        let normalized_htu = normalize_htu(htu)?;
        let jwk = self.public_jwk()?;
        let mut jti_bytes = [0u8; 16];
        getrandom::getrandom(&mut jti_bytes)
            .map_err(|e| DpopError::Entropy(format!("jti entropy failed: {e}")))?;
        let jti = URL_SAFE_NO_PAD.encode(jti_bytes);
        let iat = iat_override.unwrap_or_else(|| Utc::now().timestamp());

        let header = json!({
            "typ": DPOP_TYP,
            "alg": DPOP_ALG,
            "jwk": jwk,
        });
        let mut payload = serde_json::Map::new();
        payload.insert("jti".to_string(), Value::String(jti));
        payload.insert("htm".to_string(), Value::String(method));
        payload.insert("htu".to_string(), Value::String(normalized_htu));
        payload.insert("iat".to_string(), Value::Number(iat.into()));
        if let Some(tok) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("ath".to_string(), Value::String(compute_ath(tok)));
        }
        if let Some(n) = nonce.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("nonce".to_string(), Value::String(n.to_string()));
        }

        let header_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&header)
                .map_err(|e| DpopError::InvalidProof(format!("header encode: {e}")))?,
        );
        let payload_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&Value::Object(payload))
                .map_err(|e| DpopError::InvalidProof(format!("payload encode: {e}")))?,
        );
        let signing_input = format!("{header_b64}.{payload_b64}");
        let sig: Signature = self.signing_key.sign(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

/// RFC 9449 §4.2: strips query and fragment components from the HTTP URI.
pub fn normalize_htu(raw_url: &str) -> Result<String, DpopError> {
    let mut parsed = Url::parse(raw_url.trim())
        .map_err(|e| DpopError::InvalidHtu(format!("{e}: {raw_url}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(DpopError::InvalidHtu(format!(
                "unsupported scheme '{other}'"
            )));
        }
    }
    if parsed.host_str().is_none() {
        return Err(DpopError::InvalidHtu("missing host in htu".to_string()));
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

/// Computes the RFC 9449 `ath` (access token hash): base64url(SHA-256(ASCII(access_token))).
pub fn compute_ath(access_token: &str) -> String {
    let digest = Sha256::digest(access_token.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDpopProof {
    pub jti: String,
    pub htm: String,
    pub htu: String,
    pub iat: i64,
    pub ath: Option<String>,
    pub nonce: Option<String>,
    pub jwk: DpopPublicJwk,
    pub thumbprint: String,
}

/// Verifies an RFC 9449 compact ES256 DPoP proof JWT against expected HTTP method, URI,
/// optional access token (`ath`), optional server `nonce`, and timestamp skew bounds.
pub fn verify_proof(
    proof_jwt: &str,
    expected_htm: &str,
    expected_htu: &str,
    expected_access_token: Option<&str>,
    expected_nonce: Option<&str>,
    now_secs: i64,
    max_skew_secs: i64,
) -> Result<VerifiedDpopProof, DpopError> {
    let mut parts = proof_jwt.trim().split('.');
    let header_b64 = parts
        .next()
        .ok_or_else(|| DpopError::InvalidProof("missing JWS header".to_string()))?;
    let payload_b64 = parts
        .next()
        .ok_or_else(|| DpopError::InvalidProof("missing JWS payload".to_string()))?;
    let sig_b64 = parts
        .next()
        .ok_or_else(|| DpopError::InvalidProof("missing JWS signature".to_string()))?;
    if parts.next().is_some() {
        return Err(DpopError::InvalidProof(
            "expected exactly 3 JWS segments".to_string(),
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64.as_bytes())
        .map_err(|e| DpopError::InvalidProof(format!("invalid header base64url: {e}")))?;
    let header: Value = serde_json::from_slice(&header_bytes)
        .map_err(|e| DpopError::InvalidProof(format!("invalid header JSON: {e}")))?;

    let typ = header
        .get("typ")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !typ.eq_ignore_ascii_case(DPOP_TYP) {
        return Err(DpopError::ClaimMismatch {
            claim: "typ",
            detail: format!("expected '{DPOP_TYP}', got '{typ}'"),
        });
    }
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if alg != DPOP_ALG {
        return Err(DpopError::ClaimMismatch {
            claim: "alg",
            detail: format!("expected '{DPOP_ALG}', got '{alg}'"),
        });
    }
    let jwk_val = header
        .get("jwk")
        .ok_or_else(|| DpopError::InvalidProof("missing header jwk".to_string()))?;
    let jwk: DpopPublicJwk = serde_json::from_value(jwk_val.clone())
        .map_err(|e| DpopError::InvalidProof(format!("invalid header jwk: {e}")))?;
    let verifying_key = jwk.to_verifying_key()?;

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| DpopError::InvalidProof(format!("invalid signature base64url: {e}")))?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| DpopError::InvalidSignature)?;
    let signing_input = format!("{header_b64}.{payload_b64}");
    verifying_key
        .verify(signing_input.as_bytes(), &sig)
        .map_err(|_| DpopError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|e| DpopError::InvalidProof(format!("invalid payload base64url: {e}")))?;
    let payload: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|e| DpopError::InvalidProof(format!("invalid payload JSON: {e}")))?;

    let jti = payload
        .get("jti")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| DpopError::ClaimMismatch {
            claim: "jti",
            detail: "missing or empty jti".to_string(),
        })?
        .to_string();

    let htm = payload
        .get("htm")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let want_htm = expected_htm.trim().to_ascii_uppercase();
    if htm != want_htm {
        return Err(DpopError::ClaimMismatch {
            claim: "htm",
            detail: format!("expected '{want_htm}', got '{htm}'"),
        });
    }

    let htu = payload
        .get("htu")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let want_htu = normalize_htu(expected_htu)?;
    if htu != want_htu {
        return Err(DpopError::ClaimMismatch {
            claim: "htu",
            detail: format!("expected '{want_htu}', got '{htu}'"),
        });
    }

    let iat = payload
        .get("iat")
        .and_then(Value::as_i64)
        .ok_or_else(|| DpopError::ClaimMismatch {
            claim: "iat",
            detail: "missing integer iat".to_string(),
        })?;
    let skew = (now_secs - iat).abs();
    if skew > max_skew_secs.max(0) {
        return Err(DpopError::ClaimMismatch {
            claim: "iat",
            detail: format!("iat {iat} exceeds skew {max_skew_secs}s from {now_secs}"),
        });
    }

    let ath = payload
        .get("ath")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    if let Some(tok) = expected_access_token {
        let want_ath = compute_ath(tok);
        if ath.as_deref() != Some(want_ath.as_str()) {
            return Err(DpopError::ClaimMismatch {
                claim: "ath",
                detail: "access token hash mismatch".to_string(),
            });
        }
    }

    let nonce = payload
        .get("nonce")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    if let Some(want_nonce) = expected_nonce
        && nonce.as_deref() != Some(want_nonce)
    {
        return Err(DpopError::ClaimMismatch {
            claim: "nonce",
            detail: format!("expected '{want_nonce}', got {:?}", nonce),
        });
    }

    let thumbprint = jwk.thumbprint();
    Ok(VerifiedDpopProof {
        jti,
        htm,
        htu,
        iat,
        ath,
        nonce,
        jwk,
        thumbprint,
    })
}

/// Parses an HTTP `Date` header (RFC 7231 IMF-fixdate or RFC 2822) into Unix seconds.
pub fn parse_http_date_secs(date_header: &str) -> Option<i64> {
    let trimmed = date_header.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.timestamp());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%a, %d %b %Y %H:%M:%S GMT") {
        return Some(naive.and_utc().timestamp());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%A, %d-%b-%y %H:%M:%S GMT") {
        return Some(naive.and_utc().timestamp());
    }
    None
}

/// Normalized response returned by the caller's HTTP closure inside
/// [`execute_dpop_request_with_retry`].
#[derive(Debug, Clone)]
pub struct DpopHttpResponse<T> {
    pub status: u16,
    pub dpop_nonce: Option<String>,
    pub date_header: Option<String>,
    pub error_code: Option<String>,
    pub payload: T,
}

#[derive(Debug, Clone)]
pub struct DpopRetryResult<T> {
    pub response: DpopHttpResponse<T>,
    pub attempts: usize,
    pub final_nonce: Option<String>,
    pub final_iat_override: Option<i64>,
}

/// Extracts an OAuth error code (`use_dpop_nonce`, `invalid_dpop_proof`) from either
/// a JSON body (`{"error":"..."}`) or `WWW-Authenticate` header string.
pub fn extract_dpop_error_code(body: &str, www_authenticate: Option<&str>) -> Option<String> {
    if let Ok(val) = serde_json::from_str::<Value>(body)
        && let Some(code) = val.get("error").and_then(Value::as_str)
    {
        let trimmed = code.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(hdr) = www_authenticate {
        for token in hdr.split([',', ' ']) {
            if let Some(rest) = token.trim().strip_prefix("error=") {
                let cleaned = rest.trim_matches('"').trim();
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

/// Executes an HTTP request carrying a freshly generated RFC 9449 DPoP proof, automatically
/// retrying up to **2 times** when the authorization/resource server responds with:
/// - `use_dpop_nonce` (extracting the new nonce from `DPoP-Nonce`), or
/// - `invalid_dpop_proof` (correcting client clock skew from the HTTP `Date` header and
///   adopting any supplied `DPoP-Nonce`).
pub async fn execute_dpop_request_with_retry<T, F, Fut>(
    key_pair: &DpopKeyPair,
    htm: &str,
    htu: &str,
    access_token: Option<&str>,
    initial_nonce: Option<String>,
    initial_iat_override: Option<i64>,
    mut send_fn: F,
) -> Result<DpopRetryResult<T>, DpopError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<DpopHttpResponse<T>, DpopError>>,
{
    let mut nonce = initial_nonce.filter(|s| !s.trim().is_empty());
    let mut iat_override = initial_iat_override;
    let mut attempts = 0usize;

    loop {
        attempts += 1;
        let proof = key_pair.create_proof(
            htm,
            htu,
            access_token,
            nonce.as_deref(),
            iat_override,
        )?;
        let resp = send_fn(proof).await?;

        if let Some(new_nonce) = resp
            .dpop_nonce
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            nonce = Some(new_nonce.to_string());
        }

        let err_code = resp.error_code.as_deref().unwrap_or("");
        let is_nonce_err = err_code.eq_ignore_ascii_case("use_dpop_nonce");
        let is_proof_err = err_code.eq_ignore_ascii_case("invalid_dpop_proof");

        if attempts <= DPOP_MAX_RETRIES && (is_nonce_err || is_proof_err) {
            let mut should_retry = false;
            if is_nonce_err && nonce.is_some() {
                should_retry = true;
            }
            if is_proof_err {
                if let Some(server_secs) = resp
                    .date_header
                    .as_deref()
                    .and_then(parse_http_date_secs)
                {
                    iat_override = Some(server_secs);
                    should_retry = true;
                } else if resp.dpop_nonce.is_some() {
                    should_retry = true;
                }
            }
            if should_retry {
                continue;
            }
        }

        return Ok(DpopRetryResult {
            response: resp,
            attempts,
            final_nonce: nonce,
            final_iat_override: iat_override,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn dpop_keypair_pkcs8_roundtrip_and_thumbprint_are_stable() {
        let kp = DpopKeyPair::generate().expect("generate P-256 DPoP key");
        let jwk = kp.public_jwk().unwrap();
        assert_eq!(jwk.kty, "EC");
        assert_eq!(jwk.crv, "P-256");
        let tp1 = kp.jwk_thumbprint().unwrap();
        assert_eq!(tp1.len(), 43); // 32-byte SHA-256 in base64url no-pad

        let b64 = kp.to_pkcs8_b64().unwrap();
        let restored = DpopKeyPair::from_pkcs8_b64(&b64).unwrap();
        assert_eq!(restored.public_jwk().unwrap(), jwk);
        assert_eq!(restored.jwk_thumbprint().unwrap(), tp1);
    }

    #[test]
    fn dpop_proof_create_and_verify_with_htu_normalization_and_ath() {
        let kp = DpopKeyPair::generate().unwrap();
        let now = 1_750_000_000i64;
        let proof = kp
            .create_proof(
                "post",
                "https://oauth2.googleapis.com/token?foo=bar#frag",
                Some("ya29.test-access-token"),
                Some("srv-nonce-1"),
                Some(now),
            )
            .unwrap();

        let verified = verify_proof(
            &proof,
            "POST",
            "https://oauth2.googleapis.com/token?ignored=1",
            Some("ya29.test-access-token"),
            Some("srv-nonce-1"),
            now + 5,
            60,
        )
        .expect("proof must verify");

        assert_eq!(verified.htm, "POST");
        assert_eq!(verified.htu, "https://oauth2.googleapis.com/token");
        assert_eq!(verified.thumbprint, kp.jwk_thumbprint().unwrap());
        assert_eq!(verified.nonce.as_deref(), Some("srv-nonce-1"));
        assert_eq!(
            verified.ath.as_deref(),
            Some(compute_ath("ya29.test-access-token").as_str())
        );

        // Wrong access token must fail ath verification
        let bad = verify_proof(
            &proof,
            "POST",
            "https://oauth2.googleapis.com/token",
            Some("wrong-token"),
            Some("srv-nonce-1"),
            now,
            60,
        );
        assert!(matches!(
            bad,
            Err(DpopError::ClaimMismatch { claim: "ath", .. })
        ));
    }

    #[test]
    fn parse_http_date_handles_imf_fixdate() {
        assert_eq!(
            parse_http_date_secs("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
    }

    #[tokio::test]
    async fn dpop_retry_recovers_from_nonce_and_clock_skew_within_two_retries() {
        let kp = DpopKeyPair::generate().unwrap();
        let server_now = 1_760_000_000i64;
        let server_date = DateTime::from_timestamp(server_now, 0)
            .unwrap()
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        let seen_proofs = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = seen_proofs.clone();

        let result = execute_dpop_request_with_retry(
            &kp,
            "POST",
            "https://oauth2.googleapis.com/token",
            None,
            None,
            Some(server_now + 3600), // skewed 1 hour ahead!
            move |proof| {
                let seen_clone = seen_clone.clone();
                let server_date = server_date.clone();
                async move {
                    let mut guard = seen_clone.lock().unwrap();
                    guard.push(proof.clone());
                    let call_idx = guard.len();
                    drop(guard);

                    if call_idx == 1 {
                        // First call fails with use_dpop_nonce
                        return Ok(DpopHttpResponse {
                            status: 400,
                            dpop_nonce: Some("fresh-nonce-xyz".to_string()),
                            date_header: Some(server_date),
                            error_code: Some("use_dpop_nonce".to_string()),
                            payload: "need nonce",
                        });
                    }
                    if call_idx == 2 {
                        // Second call has nonce, fails with invalid_dpop_proof due to clock skew
                        let v = verify_proof(
                            &proof,
                            "POST",
                            "https://oauth2.googleapis.com/token",
                            None,
                            Some("fresh-nonce-xyz"),
                            server_now,
                            10,
                        );
                        assert!(v.is_err(), "skewed clock should fail verification");
                        return Ok(DpopHttpResponse {
                            status: 400,
                            dpop_nonce: Some("fresh-nonce-xyz".to_string()),
                            date_header: Some(server_date),
                            error_code: Some("invalid_dpop_proof".to_string()),
                            payload: "clock skew",
                        });
                    }
                    // Third call must verify with both nonce and corrected iat!
                    let v = verify_proof(
                        &proof,
                        "POST",
                        "https://oauth2.googleapis.com/token",
                        None,
                        Some("fresh-nonce-xyz"),
                        server_now,
                        10,
                    )
                    .expect("3rd attempt proof must verify");
                    assert_eq!(v.iat, server_now);
                    Ok(DpopHttpResponse {
                        status: 200,
                        dpop_nonce: Some("fresh-nonce-xyz".to_string()),
                        date_header: Some(server_date),
                        error_code: None,
                        payload: "ok",
                    })
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(result.attempts, 3);
        assert_eq!(result.response.status, 200);
        assert_eq!(result.response.payload, "ok");
        assert_eq!(result.final_nonce.as_deref(), Some("fresh-nonce-xyz"));
        assert_eq!(result.final_iat_override, Some(server_now));
    }
}
