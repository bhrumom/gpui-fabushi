use base64::Engine as _;
use p256::ecdsa::signature::{Signer as _, Verifier as _};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::SubscriptionError;
use crate::payments::alipay::decode_pem_or_base64_der;

/// Required JWT header `typ` for OpenCode-compatible `x-opencode-actor` assertions.
pub const ACTOR_JWT_TYP: &str = "opencode-actor+jwt";
/// Signing algorithm for actor identity JWTs.
pub const ACTOR_JWT_ALG: &str = "ES256";
/// Fixed 120-second validity window for signed actor identity JWTs.
pub const ACTOR_JWT_TTL_SECS: i64 = 120;
/// Outbound HTTP header carrying the signed actor JWT to BYOK workspace providers.
pub const ACTOR_JWT_HEADER_NAME: &str = "x-opencode-actor";
/// Maximum allowed forward clock skew on `iat` during verification (seconds).
pub const ACTOR_JWT_MAX_CLOCK_SKEW_SECS: i64 = 30;

/// Claims encoded in a signed `x-opencode-actor` ES256 JWT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorJwtClaims {
    pub sub: String,
    pub workspace_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_slug: Option<String>,
    pub iat: i64,
    pub exp: i64,
}

/// Caller identity inputs used to mint an `x-opencode-actor` JWT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorJwtInput {
    pub sub: String,
    pub workspace_id: String,
    pub role: String,
    pub email: Option<String>,
    pub api_key_id: Option<String>,
    pub provider_slug: Option<String>,
}

/// RFC 7517 P-256 EC public JWK published at `/.well-known/jwks.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkEcPublicKey {
    pub kty: String,
    pub crv: String,
    pub alg: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub kid: String,
    pub x: String,
    pub y: String,
}

/// RFC 7517 JSON Web Key Set document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocument {
    pub keys: Vec<JwkEcPublicKey>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ActorJwtHeader {
    alg: String,
    typ: String,
    kid: String,
}

/// P-256 ES256 signer and JWKS publisher for OpenCode-compatible `x-opencode-actor` headers.
#[derive(Clone)]
pub struct ActorJwtSigner {
    signing_key: SigningKey,
    kid: String,
    jwk: JwkEcPublicKey,
}

impl std::fmt::Debug for ActorJwtSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActorJwtSigner")
            .field("kid", &self.kid)
            .field("alg", &ACTOR_JWT_ALG)
            .finish()
    }
}

impl ActorJwtSigner {
    /// Generates a fresh cryptographically random P-256 signing key.
    pub fn generate() -> Result<Self, SubscriptionError> {
        let rng = SystemRandom::new();
        let mut scalar = [0u8; 32];
        for _ in 0..16 {
            rng.fill(&mut scalar).map_err(|_| {
                SubscriptionError::InvalidKeyMaterial("CSPRNG failure generating P-256 key".into())
            })?;
            if let Ok(signing_key) = SigningKey::from_slice(&scalar) {
                return Self::from_signing_key(signing_key);
            }
        }
        Err(SubscriptionError::InvalidKeyMaterial(
            "failed to sample valid P-256 scalar".to_string(),
        ))
    }

    /// Loads a P-256 PKCS#8 private key from PEM or raw Base64 DER.
    pub fn from_pkcs8_pem_or_b64(pem_or_b64: &str) -> Result<Self, SubscriptionError> {
        let der = decode_pem_or_base64_der(pem_or_b64)?;
        let secret = p256::SecretKey::from_pkcs8_der(&der).map_err(|e| {
            SubscriptionError::InvalidKeyMaterial(format!("invalid P-256 PKCS#8 private key: {e}"))
        })?;
        Self::from_signing_key(SigningKey::from(secret))
    }

    /// Loads a configured P-256 PKCS#8 key if present and non-empty (failing closed if malformed),
    /// or generates an ephemeral keypair when `None` / empty.
    pub fn from_pkcs8_or_generate(
        maybe_pem_or_b64: Option<&str>,
    ) -> Result<Self, SubscriptionError> {
        match maybe_pem_or_b64.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Self::from_pkcs8_pem_or_b64(raw),
            None => Self::generate(),
        }
    }

    fn from_signing_key(signing_key: SigningKey) -> Result<Self, SubscriptionError> {
        let verifying_key = *signing_key.verifying_key();
        let encoded = verifying_key.to_encoded_point(false);
        let x_bytes = encoded.x().ok_or_else(|| {
            SubscriptionError::InvalidKeyMaterial("missing P-256 x coordinate".to_string())
        })?;
        let y_bytes = encoded.y().ok_or_else(|| {
            SubscriptionError::InvalidKeyMaterial("missing P-256 y coordinate".to_string())
        })?;

        let x = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(x_bytes);
        let y = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(y_bytes);

        // RFC 7638 canonical JWK thumbprint (members sorted lexicographically: crv, kty, x, y).
        let canonical_thumbprint_input =
            format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let thumbprint_digest = Sha256::digest(canonical_thumbprint_input.as_bytes());
        let kid = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(thumbprint_digest);

        let jwk = JwkEcPublicKey {
            kty: "EC".to_string(),
            crv: "P-256".to_string(),
            alg: ACTOR_JWT_ALG.to_string(),
            key_use: "sig".to_string(),
            kid: kid.clone(),
            x,
            y,
        };

        Ok(Self {
            signing_key,
            kid,
            jwk,
        })
    }

    /// Exports the P-256 private key as PKCS#8 PEM armor (for rotation persistence / testing).
    pub fn to_pkcs8_pem(&self) -> Result<String, SubscriptionError> {
        let secret = p256::SecretKey::from(&self.signing_key);
        let der = secret.to_pkcs8_der().map_err(|e| {
            SubscriptionError::InvalidKeyMaterial(format!("PKCS#8 DER encoding failed: {e}"))
        })?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_bytes());
        let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            if let Ok(line) = std::str::from_utf8(chunk) {
                pem.push_str(line);
                pem.push('\n');
            }
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        Ok(pem)
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    pub fn jwk(&self) -> &JwkEcPublicKey {
        &self.jwk
    }

    pub fn jwks(&self) -> JwksDocument {
        JwksDocument {
            keys: vec![self.jwk.clone()],
        }
    }
}

impl ActorJwtSigner {
    /// Mints a compact ES256 JWS (`typ: opencode-actor+jwt`, `exp = iat + 120`) for forwarding
    /// caller identity to a workspace BYOK provider.
    pub fn sign_actor_jwt(
        &self,
        input: &ActorJwtInput,
        now_secs: i64,
    ) -> Result<String, SubscriptionError> {
        if input.sub.trim().is_empty()
            || input.workspace_id.trim().is_empty()
            || input.role.trim().is_empty()
        {
            return Err(SubscriptionError::InvalidInput(
                "actor JWT requires non-empty sub, workspace_id, and role".to_string(),
            ));
        }

        let header = ActorJwtHeader {
            alg: ACTOR_JWT_ALG.to_string(),
            typ: ACTOR_JWT_TYP.to_string(),
            kid: self.kid.clone(),
        };
        let claims = ActorJwtClaims {
            sub: input.sub.clone(),
            workspace_id: input.workspace_id.clone(),
            role: input.role.clone(),
            email: input.email.clone(),
            api_key_id: input.api_key_id.clone(),
            provider_slug: input.provider_slug.clone(),
            iat: now_secs,
            exp: now_secs.saturating_add(ACTOR_JWT_TTL_SECS),
        };

        let header_json = serde_json::to_vec(&header).map_err(|e| {
            SubscriptionError::InvalidJwt(format!("failed to serialize JWT header: {e}"))
        })?;
        let claims_json = serde_json::to_vec(&claims).map_err(|e| {
            SubscriptionError::InvalidJwt(format!("failed to serialize JWT claims: {e}"))
        })?;

        let header_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(header_json);
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims_json);
        let signing_input = format!("{header_b64}.{payload_b64}");

        let signature: Signature = self.signing_key.sign(signing_input.as_bytes());
        let sig_b64 =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature.to_bytes());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

/// Verifies a compact `x-opencode-actor` ES256 JWT against a published [`JwksDocument`].
pub fn verify_actor_jwt(
    token: &str,
    jwks: &JwksDocument,
    now_secs: i64,
) -> Result<ActorJwtClaims, SubscriptionError> {
    let mut parts = token.trim().split('.');
    let header_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWT header".to_string()))?;
    let payload_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWT payload".to_string()))?;
    let sig_b64 = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt("missing JWT signature".to_string()))?;
    if parts.next().is_some() {
        return Err(SubscriptionError::InvalidJwt(
            "JWT must have exactly 3 dot-separated segments".to_string(),
        ));
    }

    let header_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(header_b64.as_bytes())
        .map_err(|e| SubscriptionError::InvalidJwt(format!("invalid JWT header base64url: {e}")))?;
    let header: ActorJwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| SubscriptionError::InvalidJwt(format!("invalid JWT header JSON: {e}")))?;

    if header.alg != ACTOR_JWT_ALG {
        return Err(SubscriptionError::InvalidJwt(format!(
            "unsupported JWT alg `{}`, expected `{ACTOR_JWT_ALG}`",
            header.alg
        )));
    }
    if header.typ != ACTOR_JWT_TYP {
        return Err(SubscriptionError::InvalidJwt(format!(
            "unexpected JWT typ `{}`, expected `{ACTOR_JWT_TYP}`",
            header.typ
        )));
    }

    let jwk = jwks
        .keys
        .iter()
        .find(|k| k.kid == header.kid)
        .ok_or_else(|| SubscriptionError::UnknownKeyId(header.kid.clone()))?;
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(SubscriptionError::InvalidKeyMaterial(format!(
            "JWK `{}` must be EC P-256",
            jwk.kid
        )));
    }

    let x_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(jwk.x.as_bytes())
        .map_err(|e| SubscriptionError::InvalidKeyMaterial(format!("invalid JWK x: {e}")))?;
    let y_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(jwk.y.as_bytes())
        .map_err(|e| SubscriptionError::InvalidKeyMaterial(format!("invalid JWK y: {e}")))?;
    if x_bytes.len() != 32 || y_bytes.len() != 32 {
        return Err(SubscriptionError::InvalidKeyMaterial(
            "P-256 JWK x and y coordinates must each be 32 bytes".to_string(),
        ));
    }

    let mut sec1 = [0u8; 65];
    sec1[0] = 0x04;
    sec1[1..33].copy_from_slice(&x_bytes);
    sec1[33..65].copy_from_slice(&y_bytes);
    let vk = VerifyingKey::from_sec1_bytes(&sec1).map_err(|e| {
        SubscriptionError::InvalidKeyMaterial(format!("invalid P-256 public key point: {e}"))
    })?;

    let sig_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| {
            SubscriptionError::SignatureVerificationFailed(format!(
                "invalid JWT signature base64url: {e}"
            ))
        })?;
    if sig_bytes.len() != 64 {
        return Err(SubscriptionError::SignatureVerificationFailed(format!(
            "ES256 signature must be 64 bytes, got {}",
            sig_bytes.len()
        )));
    }
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| {
        SubscriptionError::SignatureVerificationFailed(format!("invalid ES256 signature: {e}"))
    })?;

    let signing_input = format!("{header_b64}.{payload_b64}");
    vk.verify(signing_input.as_bytes(), &sig).map_err(|_| {
        SubscriptionError::SignatureVerificationFailed(
            "actor JWT ES256 signature verification failed".to_string(),
        )
    })?;

    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|e| {
            SubscriptionError::InvalidJwt(format!("invalid JWT payload base64url: {e}"))
        })?;
    let claims: ActorJwtClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|e| SubscriptionError::InvalidJwt(format!("invalid JWT claims JSON: {e}")))?;

    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "JWT exp must be strictly greater than iat".to_string(),
        ));
    }
    if now_secs >= claims.exp {
        return Err(SubscriptionError::JwtExpired {
            exp: claims.exp,
            now: now_secs,
        });
    }
    if claims.iat > now_secs.saturating_add(ACTOR_JWT_MAX_CLOCK_SKEW_SECS) {
        return Err(SubscriptionError::JwtNotYetValid {
            iat: claims.iat,
            now: now_secs,
        });
    }

    Ok(claims)
}

/// Returns `true` if a header name starts with `x-opencode-` (ASCII case-insensitive).
pub fn is_spoofed_opencode_header(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.len() >= 11 && trimmed[..11].eq_ignore_ascii_case("x-opencode-")
}

/// Strips any client-supplied `x-opencode-*` headers before forwarding upstream to a BYOK provider.
pub fn strip_spoofed_opencode_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| !is_spoofed_opencode_header(name));
}
