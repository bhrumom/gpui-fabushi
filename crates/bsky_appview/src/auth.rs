//! Service Auth JWT (`ES256K`/`ES256`) and PDS HS256 access JWT authentication for `bsky_appview`.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use atproto_core::crypto::VerifyingKey;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::error::PdsError;
use atproto_pds::verify_service_auth_jwt;

use crate::error::{AppViewError, AppViewResult};

type HmacSha256 = Hmac<Sha256>;

/// Pluggable callback resolving an account DID to its `#atproto` [`VerifyingKey`].
pub type VerifyingKeyResolver = Arc<dyn Fn(&Did) -> Option<VerifyingKey> + Send + Sync>;

/// Pluggable callback verifying custom Bearer tokens (e.g. unified server tokens).
pub type BearerAuthHook = Arc<dyn Fn(&str) -> Option<Did> + Send + Sync>;

/// Pluggable callback validating HS256 session liveness `(did, jti, scope)` against PDS state.
pub type SessionValidator =
    Arc<dyn Fn(&Did, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;

/// Thread-safe registry for DID documents, verifying keys, HS256 secret, and custom bearer hooks.
#[derive(Clone, Default)]
pub struct AppViewAuthRegistry {
    inner: Arc<RwLock<AuthInner>>,
}

#[derive(Default)]
struct AuthInner {
    did_docs: HashMap<Did, DidDocument>,
    verifying_keys: HashMap<Did, VerifyingKey>,
    jwt_secret: Option<Vec<u8>>,
    key_resolver: Option<VerifyingKeyResolver>,
    bearer_hook: Option<BearerAuthHook>,
    session_validator: Option<SessionValidator>,
}

impl AppViewAuthRegistry {
    /// Creates an auth registry initialized with an optional HS256 JWT secret.
    pub fn new(jwt_secret: Option<Vec<u8>>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(AuthInner {
                jwt_secret,
                ..Default::default()
            })),
        }
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.inner.write().did_docs.insert(doc.id.clone(), doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.inner.write().verifying_keys.insert(did, key);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.inner.write().jwt_secret = Some(secret);
    }

    pub fn set_auth_resolver(&self, resolver: VerifyingKeyResolver) {
        self.inner.write().key_resolver = Some(resolver);
    }

    pub fn set_bearer_hook(&self, hook: BearerAuthHook) {
        self.inner.write().bearer_hook = Some(hook);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.inner.write().session_validator = Some(validator);
    }

    /// Returns a registered DID document, if any (also used for outbound service discovery).
    pub fn get_did_document(&self, did: &Did) -> Option<DidDocument> {
        self.inner.read().did_docs.get(did).cloned()
    }

    fn resolve_verifying_key(&self, did: &Did) -> Option<VerifyingKey> {
        let guard = self.inner.read();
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

    /// Authenticates an optional `Authorization: Bearer <token>` header.
    ///
    /// - Missing/empty header returns `Ok(None)`.
    /// - Present header MUST verify strictly; malformed, tampered, or expired tokens ALWAYS return `Err(401)`.
    pub fn authenticate_optional(
        &self,
        auth_header: Option<&str>,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> AppViewResult<Option<Did>> {
        let Some(raw) = auth_header.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let token = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppViewError::InvalidToken("Authorization header must use Bearer scheme".to_owned())
            })?;
        let did = self.verify_bearer_token(token, service_did, expected_lxm)?;
        Ok(Some(did))
    }

    /// Authenticates a required `Authorization: Bearer <token>` header.
    pub fn authenticate_required(
        &self,
        auth_header: Option<&str>,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> AppViewResult<Did> {
        self.authenticate_optional(auth_header, service_did, expected_lxm)?
            .ok_or_else(|| AppViewError::AuthRequired("missing Authorization header".to_owned()))
    }

    fn verify_bearer_token(
        &self,
        token: &str,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> AppViewResult<Did> {
        let mut parts = token.split('.');
        let (Some(h_b64), Some(c_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            if let Some(did) = self.try_bearer_hook(token) {
                return Ok(did);
            }
            return Err(AppViewError::InvalidToken(
                "malformed JWT structure".to_owned(),
            ));
        };

        let header_bytes = B64_URL.decode(h_b64).map_err(|_| {
            AppViewError::InvalidToken("invalid JWT header base64url".to_owned())
        })?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| AppViewError::InvalidToken("invalid JWT header JSON".to_owned()))?;

        match header.alg.as_str() {
            "ES256K" | "ES256" => {
                let claims_bytes = B64_URL.decode(c_b64).map_err(|_| {
                    AppViewError::InvalidToken("invalid service auth claims base64url".to_owned())
                })?;
                let preview: ServiceAuthPreview = serde_json::from_slice(&claims_bytes)
                    .map_err(|_| {
                        AppViewError::InvalidToken("invalid service auth claims JSON".to_owned())
                    })?;
                let iss_did = Did::parse(&preview.iss).map_err(|_| {
                    AppViewError::InvalidToken(format!("invalid service auth iss '{}'", preview.iss))
                })?;
                let vk = self.resolve_verifying_key(&iss_did).ok_or_else(|| {
                    AppViewError::InvalidToken(format!(
                        "unable to resolve verifying key for '{iss_did}'"
                    ))
                })?;
                let claims = verify_service_auth_jwt(token, None, None, &vk).map_err(|e| match e {
                    PdsError::ExpiredToken(m) => AppViewError::ExpiredToken(m),
                    other => AppViewError::InvalidToken(other.to_string()),
                })?;
                let appview_frag = format!("{}#bsky_appview", service_did.as_str());
                let notif_frag = format!("{}#bsky_notif", service_did.as_str());
                if claims.aud != service_did.as_str()
                    && claims.aud != appview_frag
                    && claims.aud != notif_frag
                {
                    return Err(AppViewError::InvalidToken(format!(
                        "service auth aud '{}' does not match '{}'",
                        claims.aud, service_did
                    )));
                }
                if let (Some(expected), Some(actual)) = (expected_lxm, claims.lxm.as_deref())
                    && actual != expected
                {
                    return Err(AppViewError::InvalidToken(format!(
                        "service auth lxm '{actual}' does not match expected '{expected}'"
                    )));
                }
                Ok(iss_did)
            }
            "HS256" => {
                let (secret, session_validator) = {
                    let g = self.inner.read();
                    (g.jwt_secret.clone(), g.session_validator.clone())
                };
                if let Some(secret_bytes) = secret {
                    verify_hs256_access_jwt(
                        h_b64,
                        c_b64,
                        s_b64,
                        &header,
                        &secret_bytes,
                        session_validator.as_ref(),
                    )
                } else if let Some(did) = self.try_bearer_hook(token) {
                    Ok(did)
                } else {
                    Err(AppViewError::InvalidToken(
                        "HS256 bearer verification not configured".to_owned(),
                    ))
                }
            }
            other => Err(AppViewError::InvalidToken(format!(
                "unsupported JWT algorithm '{other}'"
            ))),
        }
    }

    fn try_bearer_hook(&self, token: &str) -> Option<Did> {
        self.inner
            .read()
            .bearer_hook
            .as_ref()
            .and_then(|hook| hook(token))
    }
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: String,
}

#[derive(Deserialize)]
struct ServiceAuthPreview {
    iss: String,
}

#[derive(Deserialize)]
struct AccessJwtClaims {
    sub: String,
    exp: i64,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    jti: Option<String>,
}

fn verify_hs256_access_jwt(
    h_b64: &str,
    c_b64: &str,
    s_b64: &str,
    header: &JwtHeader,
    secret: &[u8],
    session_validator: Option<&SessionValidator>,
) -> AppViewResult<Did> {
    if !header.typ.is_empty() && header.typ != "at+jwt" {
        return Err(AppViewError::InvalidToken(format!(
            "unexpected JWT typ '{}', expected 'at+jwt'",
            header.typ
        )));
    }
    let sig_bytes = B64_URL.decode(s_b64).map_err(|_| {
        AppViewError::InvalidToken("invalid JWT signature encoding".to_owned())
    })?;
    let signing_input = format!("{h_b64}.{c_b64}");
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| AppViewError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let expected = mac.finalize().into_bytes();
    if sig_bytes.len() != expected.len()
        || !bool::from(sig_bytes.as_slice().ct_eq(expected.as_slice()))
    {
        return Err(AppViewError::InvalidToken(
            "JWT signature verification failed".to_owned(),
        ));
    }
    let claims_bytes = B64_URL.decode(c_b64).map_err(|_| {
        AppViewError::InvalidToken("invalid JWT claims encoding".to_owned())
    })?;
    let claims: AccessJwtClaims = serde_json::from_slice(&claims_bytes)
        .map_err(|_| AppViewError::InvalidToken("invalid JWT claims JSON".to_owned()))?;
    if claims.scope.as_deref() == Some("com.atproto.refresh") {
        return Err(AppViewError::InvalidToken(
            "refresh tokens cannot authenticate AppView requests".to_owned(),
        ));
    }
    if claims.exp < Utc::now().timestamp() {
        return Err(AppViewError::ExpiredToken("JWT has expired".to_owned()));
    }
    let did = Did::parse(&claims.sub)
        .map_err(|_| AppViewError::InvalidToken(format!("invalid JWT sub DID '{}'", claims.sub)))?;
    if let Some(validator) = session_validator {
        validator(&did, claims.jti.as_deref(), claims.scope.as_deref())
            .map_err(AppViewError::InvalidToken)?;
    }
    Ok(did)
}
