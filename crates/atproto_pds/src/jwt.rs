//! ATProto JWT issuance & verification (HS256 access/refresh with strict `typ` separation,
//! ECDSA `ES256K`/`ES256` inter-service auth JWTs, constant-time Admin Basic auth, and
//! shared [`ServiceAuthRegistry`] used by AppView, FeedGen, and Ozone).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use atproto_core::crypto::{SigningKey, VerifyingKey};
use atproto_core::encoding::{
    base64_std_decode, base64_url_nopad_decode, base64_url_nopad_encode, ct_eq, uuid_v4_string,
};
use atproto_core::syntax::{Did, DidDocument};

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
    #[serde(default)]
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
    let jti = uuid_v4_string()?;
    issue_access_jwt_with_jti(did, service_did, scope, jti, jwt_secret)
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
    let jti = uuid_v4_string()?;
    issue_refresh_jwt_with_jti(did, service_did, jti, jwt_secret)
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
    let h_b64 = base64_url_nopad_encode(&serde_json::to_vec(&header)?);
    let c_b64 = base64_url_nopad_encode(&serde_json::to_vec(claims)?);
    let signing_input = format!("{h_b64}.{c_b64}");

    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| PdsError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let sig_b64 = base64_url_nopad_encode(&mac.finalize().into_bytes());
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

    let sig_bytes = base64_url_nopad_decode(s_b64.as_bytes())
        .map_err(|_| PdsError::InvalidToken("invalid JWT signature base64url".to_owned()))?;
    let signing_input = format!("{h_b64}.{c_b64}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| PdsError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let expected_sig = mac.finalize().into_bytes();

    if !ct_eq(sig_bytes.as_slice(), expected_sig.as_slice()) {
        return Err(PdsError::InvalidToken("JWT signature mismatch".to_owned()));
    }

    let header_bytes = base64_url_nopad_decode(h_b64.as_bytes())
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

    let claims_bytes = base64_url_nopad_decode(c_b64.as_bytes())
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
        jti: uuid_v4_string()?,
        lxm: lxm.map(ToOwned::to_owned),
    };

    let h_b64 = base64_url_nopad_encode(&serde_json::to_vec(&header)?);
    let c_b64 = base64_url_nopad_encode(&serde_json::to_vec(&claims)?);
    let signing_input = format!("{h_b64}.{c_b64}");
    let sig = key.sign(signing_input.as_bytes());
    let sig_b64 = base64_url_nopad_encode(&sig);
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

    let header_bytes = base64_url_nopad_decode(h_b64.as_bytes())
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

    let sig_bytes = base64_url_nopad_decode(s_b64.as_bytes()).map_err(|_| {
        PdsError::InvalidToken("invalid service auth signature encoding".to_owned())
    })?;
    let signing_input = format!("{h_b64}.{c_b64}");
    key.verify_allow_malleable(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| {
            PdsError::InvalidToken("service auth signature verification failed".to_owned())
        })?;

    let claims_bytes = base64_url_nopad_decode(c_b64.as_bytes())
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

/// Verifies HTTP Basic authentication (`admin:<expected_password>`) in constant time.
pub fn verify_admin_basic_auth(auth_header: Option<&str>, expected_password: &str) -> PdsResult<()> {
    let raw = auth_header
        .ok_or_else(|| PdsError::AuthRequired("missing Authorization header".to_owned()))?;
    let encoded = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
        .ok_or_else(|| PdsError::InvalidToken("expected Basic authorization scheme".to_owned()))?;
    verify_basic_admin_b64(encoded.trim(), expected_password)
}

/// Verifies raw base64-encoded `admin:<expected_password>` Basic credentials in constant time.
pub fn verify_basic_admin_b64(encoded: &str, expected_password: &str) -> PdsResult<()> {
    let decoded = base64_std_decode(encoded.as_bytes())
        .map_err(|_| PdsError::InvalidToken("invalid Basic auth base64".to_owned()))?;
    let decoded_str = String::from_utf8(decoded)
        .map_err(|_| PdsError::InvalidToken("Basic auth credentials must be UTF-8".to_owned()))?;
    let Some((user, pass)) = decoded_str.split_once(':') else {
        return Err(PdsError::InvalidToken(
            "malformed Basic auth credentials".to_owned(),
        ));
    };
    let user_ok = ct_eq(user.as_bytes(), b"admin");
    let pass_ok = ct_eq(pass.as_bytes(), expected_password.as_bytes());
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

/// Pluggable callback resolving an account DID to its `#atproto` [`VerifyingKey`].
pub type SharedKeyResolver = Arc<dyn Fn(&Did) -> Option<VerifyingKey> + Send + Sync>;

/// Pluggable callback verifying custom Bearer tokens (e.g. unified server tokens).
pub type SharedBearerAuthHook = Arc<dyn Fn(&str) -> Option<Did> + Send + Sync>;

/// Pluggable callback validating HS256 session liveness `(did, jti, scope)` against PDS state.
pub type SharedSessionValidator =
    Arc<dyn Fn(&Did, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;

/// Policy controlling how [`ServiceAuthRegistry`] verifies incoming Bearer tokens.
#[derive(Clone, Copy, Debug)]
pub struct ServiceAuthPolicy<'a> {
    /// Allowed DID fragment suffixes accepted for `aud` alongside bare `service_did`
    /// (e.g. `&["bsky_appview", "bsky_notif"]`, `&["bsky_fg"]`, `&["atproto_labeler"]`).
    pub allowed_aud_fragments: &'a [&'a str],
    /// When `true`, HS256 tokens must carry `scope == "com.atproto.access"` unless
    /// `expected_lxm` equals `exempt_lxm`.
    pub require_full_access_scope: bool,
    /// Optional `lxm` exempted from `require_full_access_scope` (e.g. `com.atproto.moderation.createReport`).
    pub full_access_exempt_lxm: Option<&'a str>,
}

/// Unified thread-safe auth registry shared across `bsky_appview`, `bsky_feedgen`, and `bsky_ozone`.
#[derive(Clone, Default)]
pub struct ServiceAuthRegistry {
    inner: Arc<RwLock<ServiceAuthInner>>,
}

struct ServiceAuthInner {
    did_docs: HashMap<Did, DidDocument>,
    verifying_keys: HashMap<Did, VerifyingKey>,
    jwt_secret: Option<Vec<u8>>,
    allow_hs256: bool,
    key_resolver: Option<SharedKeyResolver>,
    bearer_hook: Option<SharedBearerAuthHook>,
    session_validator: Option<SharedSessionValidator>,
}

impl Default for ServiceAuthInner {
    fn default() -> Self {
        Self {
            did_docs: HashMap::new(),
            verifying_keys: HashMap::new(),
            jwt_secret: None,
            allow_hs256: true,
            key_resolver: None,
            bearer_hook: None,
            session_validator: None,
        }
    }
}

#[derive(Deserialize)]
struct ServiceAuthPreview {
    iss: String,
}

#[derive(Deserialize)]
struct AccessJwtClaimsPreview {
    sub: String,
    exp: i64,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    jti: Option<String>,
}

impl ServiceAuthRegistry {
    /// Creates a shared auth registry with optional HS256 secret and HS256 enable flag.
    pub fn new(jwt_secret: Option<Vec<u8>>, allow_hs256: bool) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ServiceAuthInner {
                jwt_secret,
                allow_hs256,
                ..Default::default()
            })),
        }
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .did_docs
            .insert(doc.id.clone(), doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .verifying_keys
            .insert(did, key);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .jwt_secret = Some(secret);
    }

    pub fn set_key_resolver(&self, resolver: SharedKeyResolver) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .key_resolver = Some(resolver);
    }

    pub fn set_bearer_hook(&self, hook: SharedBearerAuthHook) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .bearer_hook = Some(hook);
    }

    pub fn set_session_validator(&self, validator: SharedSessionValidator) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .session_validator = Some(validator);
    }

    pub fn get_did_document(&self, did: &Did) -> Option<DidDocument> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .did_docs
            .get(did)
            .cloned()
    }

    fn resolve_verifying_key(&self, did: &Did) -> Option<VerifyingKey> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(vk) = guard.verifying_keys.get(did) {
            return Some(vk.clone());
        }
        if let Some(doc) = guard.did_docs.get(did)
            && let Some(vm) = doc.atproto_signing_key()
            && let Ok(vk) = VerifyingKey::from_verification_method(vm)
        {
            return Some(vk);
        }
        guard.key_resolver.as_ref().and_then(|cb| cb(did))
    }

    fn try_bearer_hook(&self, token: &str) -> Option<Did> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .bearer_hook
            .as_ref()
            .and_then(|hook| hook(token))
    }

    /// Verifies a raw Bearer token (Service Auth `ES256K`/`ES256`, local PDS `HS256`, or bearer hook).
    pub fn verify_bearer_token(
        &self,
        token: &str,
        service_did: &Did,
        expected_lxm: Option<&str>,
        policy: ServiceAuthPolicy<'_>,
    ) -> PdsResult<Did> {
        let mut parts = token.split('.');
        let (Some(h_b64), Some(c_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            if let Some(did) = self.try_bearer_hook(token) {
                return Ok(did);
            }
            return Err(PdsError::InvalidToken("malformed JWT structure".to_owned()));
        };

        let header_bytes = base64_url_nopad_decode(h_b64.as_bytes())
            .map_err(|_| PdsError::InvalidToken("invalid JWT header base64url".to_owned()))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| PdsError::InvalidToken("invalid JWT header JSON".to_owned()))?;

        match header.alg.as_str() {
            "ES256K" | "ES256" => {
                let claims_bytes = base64_url_nopad_decode(c_b64.as_bytes()).map_err(|_| {
                    PdsError::InvalidToken("invalid service auth claims base64url".to_owned())
                })?;
                let preview: ServiceAuthPreview =
                    serde_json::from_slice(&claims_bytes).map_err(|_| {
                        PdsError::InvalidToken("invalid service auth claims JSON".to_owned())
                    })?;
                let iss_did = Did::parse(&preview.iss).map_err(|_| {
                    PdsError::InvalidToken(format!("invalid service auth iss '{}'", preview.iss))
                })?;
                let vk = self.resolve_verifying_key(&iss_did).ok_or_else(|| {
                    PdsError::InvalidToken(format!(
                        "unable to resolve verifying key for '{iss_did}'"
                    ))
                })?;
                let claims = verify_service_auth_jwt(token, None, expected_lxm, &vk)?;
                let aud_matches = claims.aud == service_did.as_str()
                    || policy.allowed_aud_fragments.iter().any(|frag| {
                        claims
                            .aud
                            .strip_prefix(service_did.as_str())
                            .and_then(|rest| rest.strip_prefix('#'))
                            == Some(*frag)
                    });
                if !aud_matches {
                    return Err(PdsError::InvalidToken(format!(
                        "service auth aud '{}' does not match '{}'",
                        claims.aud, service_did
                    )));
                }
                Ok(iss_did)
            }
            "HS256" => {
                let (allow_hs256, secret, session_validator) = {
                    let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
                    (
                        g.allow_hs256,
                        g.jwt_secret.clone(),
                        g.session_validator.clone(),
                    )
                };
                if !allow_hs256 {
                    return Err(PdsError::InvalidToken(
                        "HS256 access tokens are disabled on this service".to_owned(),
                    ));
                }
                if let Some(secret_bytes) = secret {
                    verify_hs256_service_access_jwt(
                        h_b64,
                        c_b64,
                        s_b64,
                        &header,
                        &secret_bytes,
                        expected_lxm,
                        policy,
                        session_validator.as_ref(),
                    )
                } else if let Some(did) = self.try_bearer_hook(token) {
                    Ok(did)
                } else {
                    Err(PdsError::InvalidToken(
                        "HS256 bearer verification not configured".to_owned(),
                    ))
                }
            }
            other => Err(PdsError::InvalidToken(format!(
                "unsupported JWT algorithm '{other}'"
            ))),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_hs256_service_access_jwt(
    h_b64: &str,
    c_b64: &str,
    s_b64: &str,
    header: &JwtHeader,
    secret: &[u8],
    expected_lxm: Option<&str>,
    policy: ServiceAuthPolicy<'_>,
    session_validator: Option<&SharedSessionValidator>,
) -> PdsResult<Did> {
    if !header.typ.is_empty() && header.typ != TYP_ACCESS_JWT {
        return Err(PdsError::InvalidToken(format!(
            "unexpected JWT typ '{}', expected '{TYP_ACCESS_JWT}'",
            header.typ
        )));
    }
    let sig_bytes = base64_url_nopad_decode(s_b64.as_bytes())
        .map_err(|_| PdsError::InvalidToken("invalid JWT signature encoding".to_owned()))?;
    let signing_input = format!("{h_b64}.{c_b64}");
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| PdsError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let expected = mac.finalize().into_bytes();
    if !ct_eq(sig_bytes.as_slice(), expected.as_slice()) {
        return Err(PdsError::InvalidToken(
            "JWT signature verification failed".to_owned(),
        ));
    }
    let claims_bytes = base64_url_nopad_decode(c_b64.as_bytes())
        .map_err(|_| PdsError::InvalidToken("invalid JWT claims encoding".to_owned()))?;
    let claims: AccessJwtClaimsPreview = serde_json::from_slice(&claims_bytes)
        .map_err(|_| PdsError::InvalidToken("invalid JWT claims JSON".to_owned()))?;
    if claims.scope.as_deref() == Some(SCOPE_REFRESH) {
        return Err(PdsError::InvalidToken(
            "refresh tokens cannot authenticate service requests".to_owned(),
        ));
    }
    if claims.exp < Utc::now().timestamp() {
        return Err(PdsError::ExpiredToken("JWT has expired".to_owned()));
    }
    let did = Did::parse(&claims.sub)
        .map_err(|_| PdsError::InvalidToken(format!("invalid JWT sub DID '{}'", claims.sub)))?;
    if let Some(validator) = session_validator {
        validator(&did, claims.jti.as_deref(), claims.scope.as_deref())
            .map_err(PdsError::InvalidToken)?;
    }
    if policy.require_full_access_scope {
        let is_exempt = policy.full_access_exempt_lxm.is_some()
            && expected_lxm == policy.full_access_exempt_lxm;
        if !is_exempt && claims.scope.as_deref() != Some(SCOPE_ACCESS) {
            return Err(PdsError::Forbidden(format!(
                "scope '{}' is not permitted; full {SCOPE_ACCESS} required",
                claims.scope.as_deref().unwrap_or("<missing>")
            )));
        }
    }
    Ok(did)
}
