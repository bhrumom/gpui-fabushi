//! ATProto JWT issuance & verification (HS256 access/refresh with strict `typ` separation,
//! ECDSA `ES256K`/`ES256` inter-service auth JWTs, and constant-time Admin Basic auth).

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as B64URL};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use atproto_core::crypto::{SigningKey, VerifyingKey};
use atproto_core::syntax::Did;

use crate::error::{PdsError, PdsResult};

type HmacSha256 = Hmac<Sha256>;

/// Access token scope for full account password sessions.
pub const SCOPE_ACCESS: &str = "com.atproto.access";
/// Access token scope for standard (non-privileged) app password sessions.
pub const SCOPE_APP_PASS: &str = "com.atproto.appPass";
/// Access token scope for privileged app password sessions.
pub const SCOPE_APP_PASS_PRIVILEGED: &str = "com.atproto.appPassPrivileged";
/// Refresh token scope (accepted ONLY by `refreshSession` and `deleteSession`).
pub const SCOPE_REFRESH: &str = "com.atproto.refresh";

/// Strict JWT `typ` header value for access tokens.
pub const TYP_ACCESS_JWT: &str = "at+jwt";
/// Strict JWT `typ` header value for refresh tokens.
pub const TYP_REFRESH_JWT: &str = "refresh+jwt";

/// Default access JWT lifetime in seconds (2 hours).
pub const ACCESS_JWT_TTL_SECS: i64 = 2 * 60 * 60;
/// Default refresh JWT lifetime in seconds (90 days).
pub const REFRESH_JWT_TTL_SECS: i64 = 90 * 24 * 60 * 60;
/// Maximum `getServiceAuth` expiration delta when `lxm` is specified (1 hour).
pub const MAX_SERVICE_AUTH_WITH_LXM_SECS: i64 = 3_600;
/// Maximum `getServiceAuth` expiration delta when `lxm` is omitted (60 seconds).
pub const MAX_SERVICE_AUTH_WITHOUT_LXM_SECS: i64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    typ: String,
}

/// Verified HS256 session token claims (access or refresh).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTokenClaims {
    pub scope: String,
    pub sub: String,
    pub aud: String,
    pub iat: i64,
    pub exp: i64,
    pub jti: String,
}

/// Verified inter-service ECDSA (`ES256K`/`ES256`) JWT claims (`com.atproto.server.getServiceAuth`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceAuthClaims {
    pub iss: String,
    pub aud: String,
    pub iat: i64,
    pub exp: i64,
    pub jti: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lxm: Option<String>,
}

/// Issues a signed HS256 access JWT (`typ: "at+jwt"`). Returns `(token, jti, exp)`.
pub fn issue_access_jwt(
    did: &Did,
    service_did: &Did,
    scope: &str,
    jwt_secret: &str,
) -> PdsResult<(String, String, i64)> {
    issue_access_jwt_with_jti(did, service_did, scope, Uuid::new_v4().to_string(), jwt_secret)
}

/// Issues a signed HS256 access JWT (`typ: "at+jwt"`) with an explicit `jti`.
pub fn issue_access_jwt_with_jti(
    did: &Did,
    service_did: &Did,
    scope: &str,
    jti: String,
    jwt_secret: &str,
) -> PdsResult<(String, String, i64)> {
    let now = Utc::now().timestamp();
    let exp = now + ACCESS_JWT_TTL_SECS;
    let claims = SessionTokenClaims {
        scope: scope.to_owned(),
        sub: did.as_str().to_owned(),
        aud: service_did.as_str().to_owned(),
        iat: now,
        exp,
        jti: jti.clone(),
    };
    let token = sign_hs256(TYP_ACCESS_JWT, &claims, jwt_secret)?;
    Ok((token, jti, exp))
}

/// Issues a signed HS256 refresh JWT (`typ: "refresh+jwt"`). Returns `(token, jti, exp)`.
pub fn issue_refresh_jwt(
    did: &Did,
    service_did: &Did,
    jwt_secret: &str,
) -> PdsResult<(String, String, i64)> {
    issue_refresh_jwt_with_jti(did, service_did, Uuid::new_v4().to_string(), jwt_secret)
}

/// Issues a signed HS256 refresh JWT (`typ: "refresh+jwt"`) with an explicit `jti`.
pub fn issue_refresh_jwt_with_jti(
    did: &Did,
    service_did: &Did,
    jti: String,
    jwt_secret: &str,
) -> PdsResult<(String, String, i64)> {
    let now = Utc::now().timestamp();
    let exp = now + REFRESH_JWT_TTL_SECS;
    let claims = SessionTokenClaims {
        scope: SCOPE_REFRESH.to_owned(),
        sub: did.as_str().to_owned(),
        aud: service_did.as_str().to_owned(),
        iat: now,
        exp,
        jti: jti.clone(),
    };
    let token = sign_hs256(TYP_REFRESH_JWT, &claims, jwt_secret)?;
    Ok((token, jti, exp))
}

/// Verifies an HS256 access JWT, strictly enforcing `typ == "at+jwt"` and valid access scope.
pub fn verify_access_jwt(
    token: &str,
    expected_aud: &Did,
    jwt_secret: &str,
) -> PdsResult<SessionTokenClaims> {
    let claims = verify_hs256(token, TYP_ACCESS_JWT, expected_aud, jwt_secret)?;
    if !matches!(
        claims.scope.as_str(),
        SCOPE_ACCESS | SCOPE_APP_PASS | SCOPE_APP_PASS_PRIVILEGED
    ) {
        return Err(PdsError::InvalidToken(format!(
            "unexpected access token scope '{}'",
            claims.scope
        )));
    }
    Ok(claims)
}

/// Verifies an HS256 refresh JWT, strictly enforcing `typ == "refresh+jwt"` and `scope == "com.atproto.refresh"`.
pub fn verify_refresh_jwt(
    token: &str,
    expected_aud: &Did,
    jwt_secret: &str,
) -> PdsResult<SessionTokenClaims> {
    let claims = verify_hs256(token, TYP_REFRESH_JWT, expected_aud, jwt_secret)?;
    if claims.scope != SCOPE_REFRESH {
        return Err(PdsError::InvalidToken(format!(
            "unexpected refresh token scope '{}'",
            claims.scope
        )));
    }
    Ok(claims)
}

fn sign_hs256(typ: &str, claims: &SessionTokenClaims, secret: &str) -> PdsResult<String> {
    let header = JwtHeader {
        alg: "HS256".to_owned(),
        typ: typ.to_owned(),
    };
    let h_b64 = B64URL.encode(serde_json::to_vec(&header)?);
    let c_b64 = B64URL.encode(serde_json::to_vec(claims)?);
    let signing_input = format!("{h_b64}.{c_b64}");

    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| PdsError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let sig_b64 = B64URL.encode(mac.finalize().into_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn verify_hs256(
    token: &str,
    expected_typ: &str,
    expected_aud: &Did,
    secret: &str,
) -> PdsResult<SessionTokenClaims> {
    let mut parts = token.split('.');
    let (Some(h_b64), Some(c_b64), Some(s_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(PdsError::InvalidToken("malformed JWT structure".to_owned()));
    };

    let sig_bytes = B64URL
        .decode(s_b64)
        .map_err(|_| PdsError::InvalidToken("invalid JWT signature base64url".to_owned()))?;
    let signing_input = format!("{h_b64}.{c_b64}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| PdsError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let expected_sig = mac.finalize().into_bytes();

    if sig_bytes.len() != expected_sig.len()
        || !bool::from(sig_bytes.as_slice().ct_eq(expected_sig.as_slice()))
    {
        return Err(PdsError::InvalidToken("JWT signature mismatch".to_owned()));
    }

    let header_bytes = B64URL
        .decode(h_b64)
        .map_err(|_| PdsError::InvalidToken("invalid JWT header base64url".to_owned()))?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| PdsError::InvalidToken("invalid JWT header JSON".to_owned()))?;
    if header.alg != "HS256" {
        return Err(PdsError::InvalidToken(format!(
            "unsupported JWT alg '{}'",
            header.alg
        )));
    }
    if header.typ != expected_typ {
        return Err(PdsError::InvalidToken(format!(
            "wrong JWT typ '{}', expected '{expected_typ}'",
            header.typ
        )));
    }

    let claims_bytes = B64URL
        .decode(c_b64)
        .map_err(|_| PdsError::InvalidToken("invalid JWT claims base64url".to_owned()))?;
    let claims: SessionTokenClaims = serde_json::from_slice(&claims_bytes)
        .map_err(|_| PdsError::InvalidToken("invalid JWT claims JSON".to_owned()))?;

    if claims.aud != expected_aud.as_str() {
        return Err(PdsError::InvalidToken(format!(
            "JWT audience '{}' does not match service '{}'",
            claims.aud, expected_aud
        )));
    }
    let now = Utc::now().timestamp();
    if claims.exp < now {
        return Err(PdsError::ExpiredToken("JWT has expired".to_owned()));
    }
    Ok(claims)
}

/// Issues an ECDSA (`ES256K` / `ES256`) inter-service auth JWT signed with the account's `#atproto` key.
pub fn issue_service_auth_jwt(
    iss: &Did,
    aud: &str,
    lxm: Option<&str>,
    exp: Option<i64>,
    key: &SigningKey,
) -> PdsResult<String> {
    if aud.trim().is_empty() {
        return Err(PdsError::InvalidRequest("aud must not be empty".to_owned()));
    }
    let now = Utc::now().timestamp();
    let max_delta = if lxm.is_some() {
        MAX_SERVICE_AUTH_WITH_LXM_SECS
    } else {
        MAX_SERVICE_AUTH_WITHOUT_LXM_SECS
    };
    let resolved_exp = match exp {
        Some(requested) => {
            if requested < now {
                return Err(PdsError::BadExpiration(
                    "requested expiration is in the past".to_owned(),
                ));
            }
            if requested > now + max_delta {
                return Err(PdsError::BadExpiration(format!(
                    "requested expiration exceeds maximum allowed window of {max_delta}s"
                )));
            }
            requested
        }
        None => now + MAX_SERVICE_AUTH_WITHOUT_LXM_SECS,
    };

    let header = JwtHeader {
        alg: key.curve().jwt_alg().to_owned(),
        typ: "JWT".to_owned(),
    };
    let claims = ServiceAuthClaims {
        iss: iss.as_str().to_owned(),
        aud: aud.to_owned(),
        iat: now,
        exp: resolved_exp,
        jti: Uuid::new_v4().to_string(),
        lxm: lxm.map(ToOwned::to_owned),
    };

    let h_b64 = B64URL.encode(serde_json::to_vec(&header)?);
    let c_b64 = B64URL.encode(serde_json::to_vec(&claims)?);
    let signing_input = format!("{h_b64}.{c_b64}");
    let sig = key.sign(signing_input.as_bytes());
    let sig_b64 = B64URL.encode(sig);
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verifies an ATProto inter-service ECDSA (`ES256K` / `ES256`) JWT against `key`.
///
/// Uses [`VerifyingKey::verify_allow_malleable`] per the ATProto JWT specification.
pub fn verify_service_auth_jwt(
    token: &str,
    expected_aud: Option<&str>,
    expected_lxm: Option<&str>,
    key: &VerifyingKey,
) -> Result<ServiceAuthClaims, PdsError> {
    let mut parts = token.split('.');
    let (Some(h_b64), Some(c_b64), Some(s_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(PdsError::InvalidToken(
            "malformed service auth JWT".to_owned(),
        ));
    };

    let header_bytes = B64URL
        .decode(h_b64)
        .map_err(|_| PdsError::InvalidToken("invalid service auth header encoding".to_owned()))?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| PdsError::InvalidToken("invalid service auth header JSON".to_owned()))?;

    let expected_alg = key.curve().jwt_alg();
    if header.alg != expected_alg {
        return Err(PdsError::InvalidToken(format!(
            "service auth JWT alg '{}' does not match key alg '{expected_alg}'",
            header.alg
        )));
    }

    let sig_bytes = B64URL
        .decode(s_b64)
        .map_err(|_| PdsError::InvalidToken("invalid service auth signature encoding".to_owned()))?;
    let signing_input = format!("{h_b64}.{c_b64}");
    key.verify_allow_malleable(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| PdsError::InvalidToken("service auth signature verification failed".to_owned()))?;

    let claims_bytes = B64URL
        .decode(c_b64)
        .map_err(|_| PdsError::InvalidToken("invalid service auth claims encoding".to_owned()))?;
    let claims: ServiceAuthClaims = serde_json::from_slice(&claims_bytes)
        .map_err(|_| PdsError::InvalidToken("invalid service auth claims JSON".to_owned()))?;

    let now = Utc::now().timestamp();
    if claims.exp < now {
        return Err(PdsError::ExpiredToken(
            "service auth JWT has expired".to_owned(),
        ));
    }
    if let Some(aud) = expected_aud
        && claims.aud != aud
    {
        return Err(PdsError::InvalidToken(format!(
            "service auth aud '{}' does not match expected '{aud}'",
            claims.aud
        )));
    }
    if let Some(lxm) = expected_lxm
        && claims.lxm.as_deref() != Some(lxm)
    {
        return Err(PdsError::InvalidToken(format!(
            "service auth lxm '{:?}' does not match expected '{lxm}'",
            claims.lxm
        )));
    }
    Ok(claims)
}

/// Verifies HTTP Basic authentication (`admin:<PDS_ADMIN_PASSWORD>`) in constant time.
pub fn verify_admin_basic_auth(auth_header: Option<&str>, expected_password: &str) -> PdsResult<()> {
    let raw = auth_header
        .ok_or_else(|| PdsError::AuthRequired("missing Authorization header".to_owned()))?;
    let encoded = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
        .ok_or_else(|| PdsError::InvalidToken("expected Basic authorization scheme".to_owned()))?;
    let decoded = BASE64_STD
        .decode(encoded.trim())
        .map_err(|_| PdsError::InvalidToken("invalid Basic auth base64".to_owned()))?;
    let decoded_str = String::from_utf8(decoded)
        .map_err(|_| PdsError::InvalidToken("Basic auth credentials must be UTF-8".to_owned()))?;
    let Some((user, pass)) = decoded_str.split_once(':') else {
        return Err(PdsError::InvalidToken(
            "malformed Basic auth credentials".to_owned(),
        ));
    };
    let user_ok = user.as_bytes().len() == 5 && bool::from(user.as_bytes().ct_eq(b"admin"));
    let pass_ok = pass.as_bytes().len() == expected_password.as_bytes().len()
        && bool::from(pass.as_bytes().ct_eq(expected_password.as_bytes()));
    if !(user_ok && pass_ok) {
        return Err(PdsError::InvalidToken(
            "invalid admin credentials".to_owned(),
        ));
    }
    Ok(())
}

/// Extracts the Bearer token value from an `Authorization` header.
pub fn extract_bearer_token(auth_header: Option<&str>) -> PdsResult<&str> {
    let raw = auth_header
        .ok_or_else(|| PdsError::AuthRequired("missing Authorization header".to_owned()))?;
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PdsError::InvalidToken("expected Bearer authorization scheme".to_owned()))
}
