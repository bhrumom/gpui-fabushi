#![forbid(unsafe_code)]

//! Pure-Rust cryptographic primitives for Fabushi MiniApp Auth:
//! - Deterministic, non-reversible per-app `openid` (`fb_oid_*`) and per-org `unionid` (`fb_uid_*`)
//!   derivation via domain-separated HMAC-SHA256.
//! - P-256 ES256 MiniApp OIDC ID tokens (`typ: "fabushi-miniapp-id+jwt"`).
//! - Replay & clock-skew window enforcement for `initData` `auth_date`.
//! - Constant-time SHA-256 secret hash verification and RFC 7636 PKCE S256 verification.
//! - Canonical MiniApp identity/permission scope validation (`openid`, `profile`, `email`, `phone`,
//!   `write_to_pm`).

use std::fmt;
use std::str::FromStr;

use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::actor_jwt::{ActorJwtSigner, JwksDocument, verify_es256_jws};
use crate::error::SubscriptionError;
use crate::std_codec::{
    b64_url_decode_no_pad, b64_url_encode_no_pad, ct_eq_bytes, hex_decode, hex_encode,
};

/// Required JWT header `typ` for Fabushi MiniApp OIDC ID tokens.
pub const MINIAPP_ID_TOKEN_TYP: &str = "fabushi-miniapp-id+jwt";
/// Prefix for deterministic per-app OpenID identifiers.
pub const MINIAPP_OPENID_PREFIX: &str = "fb_oid_";
/// Prefix for deterministic per-developer-organization UnionID identifiers.
pub const MINIAPP_UNIONID_PREFIX: &str = "fb_uid_";
/// Default maximum age (seconds) accepted for `initData` `auth_date` (5 minutes).
pub const DEFAULT_INIT_DATA_MAX_AGE_SECS: i64 = 300;
/// Default maximum forward clock skew (seconds) accepted for `initData` `auth_date`.
pub const DEFAULT_INIT_DATA_MAX_SKEW_SECS: i64 = 30;
/// Maximum allowed forward clock skew on `iat` when verifying MiniApp ID tokens (seconds).
pub const MINIAPP_ID_TOKEN_MAX_CLOCK_SKEW_SECS: i64 = 30;

const OPENID_DOMAIN_TAG: &[u8] = b"fabushi:miniapp:openid:v1\0";
const UNIONID_DOMAIN_TAG: &[u8] = b"fabushi:miniapp:unionid:v1\0";

/// Canonical MiniApp OAuth/OIDC authorization scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalMiniAppScope {
    Openid,
    Profile,
    Email,
    Phone,
    WriteToPm,
}

impl CanonicalMiniAppScope {
    /// Complete ordered list of recognized canonical MiniApp scopes.
    pub const ALL: &'static [Self] = &[
        Self::Openid,
        Self::Profile,
        Self::Email,
        Self::Phone,
        Self::WriteToPm,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openid => "openid",
            Self::Profile => "profile",
            Self::Email => "email",
            Self::Phone => "phone",
            Self::WriteToPm => "write_to_pm",
        }
    }

    /// Parses a scope string strictly against the canonical MiniApp scope catalog.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openid" => Some(Self::Openid),
            "profile" => Some(Self::Profile),
            "email" => Some(Self::Email),
            "phone" => Some(Self::Phone),
            "write_to_pm" => Some(Self::WriteToPm),
            _ => None,
        }
    }

    /// Returns the `fabushi.app/v1` manifest capability required to request this scope.
    pub const fn required_manifest_capability(self) -> &'static str {
        match self {
            Self::Openid => "identity.read",
            Self::Profile => "identity.profile",
            Self::Email => "identity.email",
            Self::Phone => "identity.phone",
            Self::WriteToPm => "chat.sendMessage",
        }
    }

    /// Returns `true` for high-sensitivity PII scopes requiring explicit user approval.
    pub const fn is_sensitive(self) -> bool {
        matches!(self, Self::Email | Self::Phone)
    }
}

impl fmt::Display for CanonicalMiniAppScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanonicalMiniAppScope {
    type Err = SubscriptionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            SubscriptionError::InvalidInput(format!("unsupported miniapp scope `{}`", s.trim()))
        })
    }
}

/// Returns `true` when `scope` is one of the canonical Fabushi MiniApp scopes.
pub fn is_valid_miniapp_scope(scope: &str) -> bool {
    CanonicalMiniAppScope::parse(scope).is_some()
}

/// Validates and deduplicates a list of scope strings, failing closed on any unknown scope.
pub fn parse_and_validate_scopes<S: AsRef<str>>(
    scopes: &[S],
) -> Result<Vec<CanonicalMiniAppScope>, SubscriptionError> {
    let mut parsed = Vec::with_capacity(scopes.len());
    for raw in scopes {
        let scope = CanonicalMiniAppScope::from_str(raw.as_ref())?;
        if !parsed.contains(&scope) {
            parsed.push(scope);
        }
    }
    Ok(parsed)
}

/// Derives a deterministic, non-reversible, per-app isolated OpenID (`fb_oid_<base64url>`)
/// using domain-separated length-prefixed HMAC-SHA256.
pub fn derive_miniapp_openid(platform_secret: &[u8], app_id: &str, user_id: u64) -> String {
    derive_scoped_identifier(
        platform_secret,
        OPENID_DOMAIN_TAG,
        MINIAPP_OPENID_PREFIX,
        app_id,
        user_id,
    )
}

/// Derives a deterministic, non-reversible, per-developer-organization UnionID
/// (`fb_uid_<base64url>`) shared across apps belonging to the same organization.
pub fn derive_miniapp_unionid(
    platform_secret: &[u8],
    developer_org_id: &str,
    user_id: u64,
) -> String {
    derive_scoped_identifier(
        platform_secret,
        UNIONID_DOMAIN_TAG,
        MINIAPP_UNIONID_PREFIX,
        developer_org_id,
        user_id,
    )
}

fn derive_scoped_identifier(
    platform_secret: &[u8],
    domain_tag: &[u8],
    prefix: &str,
    scope_id: &str,
    user_id: u64,
) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, platform_secret);
    let scope_bytes = scope_id.as_bytes();
    let mut msg = Vec::with_capacity(domain_tag.len() + 8 + scope_bytes.len() + 1 + 8);
    msg.extend_from_slice(domain_tag);
    msg.extend_from_slice(&(scope_bytes.len() as u64).to_be_bytes());
    msg.extend_from_slice(scope_bytes);
    msg.push(0);
    msg.extend_from_slice(&user_id.to_be_bytes());
    let tag = hmac::sign(&key, &msg);
    format!("{prefix}{}", b64_url_encode_no_pad(tag.as_ref()))
}

/// OIDC-compatible ES256 ID token claims minted for an authenticated MiniApp user session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniAppIdTokenClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unionid: Option<String>,
    pub auth_date: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub iat: i64,
    pub exp: i64,
}

/// Signs [`MiniAppIdTokenClaims`] into a compact P-256 ES256 JWT with header
/// `typ: "fabushi-miniapp-id+jwt"`.
pub fn sign_miniapp_id_token(
    signer: &ActorJwtSigner,
    claims: &MiniAppIdTokenClaims,
) -> Result<String, SubscriptionError> {
    if claims.iss.trim().is_empty()
        || claims.aud.trim().is_empty()
        || claims.sub.trim().is_empty()
    {
        return Err(SubscriptionError::InvalidInput(
            "miniapp ID token requires non-empty iss, aud, and sub".to_string(),
        ));
    }
    if claims.auth_date <= 0 {
        return Err(SubscriptionError::InvalidInput(
            "miniapp ID token requires positive auth_date".to_string(),
        ));
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "miniapp ID token exp must be strictly greater than iat".to_string(),
        ));
    }
    parse_and_validate_scopes(&claims.scopes)?;
    signer.sign_es256_jws(MINIAPP_ID_TOKEN_TYP, claims)
}

/// Verifies a compact P-256 ES256 MiniApp ID token against `jwks`, checking signature,
/// `typ == "fabushi-miniapp-id+jwt"`, `iss`, `aud`, expiry, clock skew, and canonical scopes.
pub fn verify_miniapp_id_token(
    jwks: &JwksDocument,
    token: &str,
    expected_iss: &str,
    expected_aud: &str,
    now_secs: i64,
) -> Result<MiniAppIdTokenClaims, SubscriptionError> {
    if expected_iss.trim().is_empty() || expected_aud.trim().is_empty() {
        return Err(SubscriptionError::InvalidInput(
            "expected_iss and expected_aud must be non-empty".to_string(),
        ));
    }

    let claims: MiniAppIdTokenClaims = verify_es256_jws(token, jwks, MINIAPP_ID_TOKEN_TYP)?;

    if claims.iss != expected_iss {
        return Err(SubscriptionError::InvalidJwt(format!(
            "miniapp ID token iss `{}` does not match expected `{expected_iss}`",
            claims.iss
        )));
    }
    if claims.aud != expected_aud {
        return Err(SubscriptionError::InvalidJwt(format!(
            "miniapp ID token aud `{}` does not match expected `{expected_aud}`",
            claims.aud
        )));
    }
    if claims.sub.trim().is_empty() {
        return Err(SubscriptionError::InvalidJwt(
            "miniapp ID token sub must be non-empty".to_string(),
        ));
    }
    if claims.auth_date <= 0 {
        return Err(SubscriptionError::InvalidJwt(
            "miniapp ID token auth_date must be positive".to_string(),
        ));
    }
    if claims.exp <= claims.iat {
        return Err(SubscriptionError::InvalidJwt(
            "miniapp ID token exp must be strictly greater than iat".to_string(),
        ));
    }
    if now_secs >= claims.exp {
        return Err(SubscriptionError::JwtExpired {
            exp: claims.exp,
            now: now_secs,
        });
    }
    if claims.iat > now_secs.saturating_add(MINIAPP_ID_TOKEN_MAX_CLOCK_SKEW_SECS) {
        return Err(SubscriptionError::JwtNotYetValid {
            iat: claims.iat,
            now: now_secs,
        });
    }
    parse_and_validate_scopes(&claims.scopes)
        .map_err(|e| SubscriptionError::InvalidJwt(e.to_string()))?;

    Ok(claims)
}

/// Validates `initData` `auth_date` freshness against `now_secs`, rejecting both stale replay
/// payloads older than `max_age_secs` (default [`DEFAULT_INIT_DATA_MAX_AGE_SECS`] = 300s) and
/// future timestamps exceeding `max_skew_secs` (default [`DEFAULT_INIT_DATA_MAX_SKEW_SECS`] = 30s).
pub fn verify_init_data_auth_date(
    auth_date: i64,
    now_secs: i64,
    max_age_secs: i64,
    max_skew_secs: i64,
) -> Result<(), SubscriptionError> {
    if max_age_secs < 0 || max_skew_secs < 0 {
        return Err(SubscriptionError::InvalidInput(
            "max_age_secs and max_skew_secs must be non-negative".to_string(),
        ));
    }
    if auth_date <= 0 {
        return Err(SubscriptionError::InvalidInput(
            "auth_date must be a positive Unix timestamp".to_string(),
        ));
    }

    if now_secs > auth_date
        && now_secs.abs_diff(auth_date) > u64::try_from(max_age_secs).unwrap_or(0)
    {
        return Err(SubscriptionError::TimestampOutOfTolerance {
            timestamp: auth_date,
            now: now_secs,
            tolerance_secs: max_age_secs,
        });
    }
    if auth_date > now_secs
        && auth_date.abs_diff(now_secs) > u64::try_from(max_skew_secs).unwrap_or(0)
    {
        return Err(SubscriptionError::TimestampOutOfTolerance {
            timestamp: auth_date,
            now: now_secs,
            tolerance_secs: max_skew_secs,
        });
    }

    Ok(())
}

/// Generates a CSPRNG-backed URL-safe secret token with `prefix` (e.g. `fb_app_`, `fb_whsec_`).
pub fn generate_miniapp_secret(
    prefix: &str,
    random_bytes: usize,
) -> Result<String, SubscriptionError> {
    if !(16..=64).contains(&random_bytes) {
        return Err(SubscriptionError::InvalidInput(
            "random_bytes must be between 16 and 64".to_string(),
        ));
    }
    let rng = SystemRandom::new();
    let mut buf = vec![0u8; random_bytes];
    rng.fill(&mut buf).map_err(|_| {
        SubscriptionError::InvalidKeyMaterial("CSPRNG failure generating miniapp secret".into())
    })?;
    Ok(format!("{prefix}{}", b64_url_encode_no_pad(&buf)))
}

/// Computes the lowercase SHA-256 hex digest of a one-time secret (auth code, app secret, token).
pub fn hash_one_time_secret(raw: &str) -> String {
    hex_encode(digest(&SHA256, raw.as_bytes()).as_ref())
}

/// Constant-time verification of `raw` against a stored 64-char SHA-256 hex digest.
pub fn verify_secret_hash_ct(raw: &str, expected_hex: &str) -> bool {
    let Ok(expected_bytes) = hex_decode(expected_hex.trim()) else {
        return false;
    };
    if expected_bytes.len() != 32 {
        return false;
    }
    let actual = digest(&SHA256, raw.as_bytes());
    ct_eq_bytes(actual.as_ref(), &expected_bytes)
}

fn is_valid_pkce_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Computes an RFC 7636 PKCE `S256` challenge (`BASE64URL-NO-PAD(SHA256(verifier))`) after
/// validating `verifier` syntax and length (`43..=128` unreserved ASCII characters).
pub fn compute_pkce_s256_challenge(verifier: &str) -> Result<String, SubscriptionError> {
    if !is_valid_pkce_verifier(verifier) {
        return Err(SubscriptionError::InvalidInput(
            "PKCE code_verifier must be 43..=128 unreserved RFC 7636 ASCII characters".to_string(),
        ));
    }
    let hashed = digest(&SHA256, verifier.as_bytes());
    Ok(b64_url_encode_no_pad(hashed.as_ref()))
}

/// Constant-time RFC 7636 PKCE `S256` verification (`BASE64URL-NO-PAD(SHA256(verifier)) == challenge`).
pub fn verify_pkce_s256(verifier: &str, expected_challenge: &str) -> bool {
    if !is_valid_pkce_verifier(verifier) || expected_challenge.len() != 43 {
        return false;
    }
    let Ok(expected_bytes) = b64_url_decode_no_pad(expected_challenge.as_bytes()) else {
        return false;
    };
    if expected_bytes.len() != 32 {
        return false;
    }
    let actual = digest(&SHA256, verifier.as_bytes());
    ct_eq_bytes(actual.as_ref(), &expected_bytes)
}
