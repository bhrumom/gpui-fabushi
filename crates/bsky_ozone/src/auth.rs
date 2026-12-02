//! Ozone authentication (Basic Admin, ES256K/ES256 Service Auth JWT, HS256 PDS JWT) and 4-tier RBAC.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::tools_ozone::moderation::ModEvent;
use atproto_core::lexicon::tools_ozone::team::TeamRole;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::error::PdsError;
use atproto_pds::verify_service_auth_jwt;

use crate::config::OzoneConfig;
use crate::error::{OzoneError, OzoneResult};
use crate::store::OzoneStore;

type HmacSha256 = Hmac<Sha256>;

/// Pluggable callback resolving an account DID to its `#atproto` [`VerifyingKey`].
pub type VerifyingKeyResolver = Arc<dyn Fn(&Did) -> Option<VerifyingKey> + Send + Sync>;

/// Pluggable callback resolving a custom Bearer token to an authenticated user [`Did`].
pub type BearerAuthHook = Arc<dyn Fn(&str) -> Option<Did> + Send + Sync>;

/// Pluggable callback validating HS256 session liveness `(did, jti, scope)` against PDS state.
pub type SessionValidator =
    Arc<dyn Fn(&Did, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;

/// Authenticated caller context resolved from HTTP `Authorization` headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OzoneCaller {
    pub did: Did,
    pub role: Option<TeamRole>,
    pub is_basic_admin: bool,
}

impl OzoneCaller {
    /// Creates an internal admin caller context (used for programmatic admin / AutoMod calls).
    pub fn admin(did: Did) -> Self {
        Self {
            did,
            role: Some(TeamRole::RoleAdmin),
            is_basic_admin: true,
        }
    }
}

/// Thread-safe registry of DID documents, verifying keys, HS256 secret, and pluggable auth hooks.
#[derive(Clone, Default)]
pub struct OzoneAuthRegistry {
    inner: Arc<RwLock<AuthRegistryInner>>,
}

#[derive(Default)]
struct AuthRegistryInner {
    did_docs: HashMap<Did, DidDocument>,
    verifying_keys: HashMap<Did, VerifyingKey>,
    jwt_secret: Option<Vec<u8>>,
    key_resolver: Option<VerifyingKeyResolver>,
    bearer_hook: Option<BearerAuthHook>,
    session_validator: Option<SessionValidator>,
}

impl OzoneAuthRegistry {
    /// Creates a new auth registry initialized with an optional HS256 JWT secret.
    pub fn new(jwt_secret: Option<Vec<u8>>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(AuthRegistryInner {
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

    /// Authenticates an incoming HTTP `Authorization` header (Basic admin OR Bearer JWT).
    pub fn authenticate(
        &self,
        auth_header: Option<&str>,
        config: &OzoneConfig,
        store: &OzoneStore,
        expected_lxm: Option<&str>,
    ) -> OzoneResult<OzoneCaller> {
        let raw = auth_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| OzoneError::AuthRequired("missing Authorization header".to_owned()))?;

        if let Some(b64) = raw.strip_prefix("Basic ").or_else(|| raw.strip_prefix("basic ")) {
            verify_basic_admin(b64.trim(), &config.admin_password)?;
            return Ok(OzoneCaller {
                did: config.admin_did.clone(),
                role: Some(TeamRole::RoleAdmin),
                is_basic_admin: true,
            });
        }

        let token = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                OzoneError::InvalidToken("Authorization must use Basic or Bearer scheme".to_owned())
            })?;

        let did = self.verify_bearer_token(token, &config.service_did, expected_lxm)?;
        let role = match store.get_member(&did)? {
            Some(m) if !m.disabled.unwrap_or(false) => Some(m.role),
            _ => None,
        };

        Ok(OzoneCaller {
            did,
            role,
            is_basic_admin: false,
        })
    }

    fn verify_bearer_token(
        &self,
        token: &str,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> OzoneResult<Did> {
        let mut parts = token.split('.');
        let (Some(h_b64), Some(c_b64), Some(s_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            if let Some(did) = self.try_bearer_hook(token) {
                return Ok(did);
            }
            return Err(OzoneError::InvalidToken("malformed JWT structure".to_owned()));
        };

        let header_bytes = B64_URL
            .decode(h_b64)
            .map_err(|_| OzoneError::InvalidToken("invalid JWT header base64url".to_owned()))?;
        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| OzoneError::InvalidToken("invalid JWT header JSON".to_owned()))?;

        match header.alg.as_str() {
            "ES256K" | "ES256" => {
                let claims_bytes = B64_URL.decode(c_b64).map_err(|_| {
                    OzoneError::InvalidToken("invalid service auth claims base64url".to_owned())
                })?;
                let preview: ServiceAuthPreview =
                    serde_json::from_slice(&claims_bytes).map_err(|_| {
                        OzoneError::InvalidToken("invalid service auth claims JSON".to_owned())
                    })?;
                let iss_did = Did::parse(&preview.iss).map_err(|_| {
                    OzoneError::InvalidToken(format!("invalid service auth iss '{}'", preview.iss))
                })?;
                let vk = self.resolve_verifying_key(&iss_did).ok_or_else(|| {
                    OzoneError::InvalidToken(format!(
                        "unable to resolve verifying key for '{iss_did}'"
                    ))
                })?;
                let claims = verify_service_auth_jwt(token, None, None, &vk).map_err(|e| match e {
                    PdsError::ExpiredToken(m) => OzoneError::ExpiredToken(m),
                    other => OzoneError::InvalidToken(other.to_string()),
                })?;
                let expected_frag = format!("{}#atproto_labeler", service_did.as_str());
                if claims.aud != service_did.as_str() && claims.aud != expected_frag {
                    return Err(OzoneError::InvalidToken(format!(
                        "service auth aud '{}' does not match '{}'",
                        claims.aud, service_did
                    )));
                }
                if let (Some(expected), Some(actual)) = (expected_lxm, claims.lxm.as_deref())
                    && actual != expected
                {
                    return Err(OzoneError::InvalidToken(format!(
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
                        expected_lxm,
                        session_validator.as_ref(),
                    )
                } else if let Some(did) = self.try_bearer_hook(token) {
                    Ok(did)
                } else {
                    Err(OzoneError::InvalidToken(
                        "HS256 bearer verification not configured".to_owned(),
                    ))
                }
            }
            other => Err(OzoneError::InvalidToken(format!(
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
    expected_lxm: Option<&str>,
    session_validator: Option<&SessionValidator>,
) -> OzoneResult<Did> {
    if !header.typ.is_empty() && header.typ != "at+jwt" {
        return Err(OzoneError::InvalidToken(format!(
            "unexpected JWT typ '{}', expected 'at+jwt'",
            header.typ
        )));
    }
    let sig_bytes = B64_URL
        .decode(s_b64)
        .map_err(|_| OzoneError::InvalidToken("invalid JWT signature encoding".to_owned()))?;
    let signing_input = format!("{h_b64}.{c_b64}");
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|e| OzoneError::Internal(format!("HMAC init failed: {e}")))?;
    mac.update(signing_input.as_bytes());
    let expected = mac.finalize().into_bytes();
    if sig_bytes.len() != expected.len() || !bool::from(sig_bytes.as_slice().ct_eq(expected.as_slice()))
    {
        return Err(OzoneError::InvalidToken("JWT signature mismatch".to_owned()));
    }
    let claims_bytes = B64_URL
        .decode(c_b64)
        .map_err(|_| OzoneError::InvalidToken("invalid JWT claims encoding".to_owned()))?;
    let claims: AccessJwtClaims = serde_json::from_slice(&claims_bytes)
        .map_err(|_| OzoneError::InvalidToken("invalid JWT claims JSON".to_owned()))?;
    if claims.scope.as_deref() == Some("com.atproto.refresh") {
        return Err(OzoneError::InvalidToken(
            "refresh tokens cannot authenticate Ozone API requests".to_owned(),
        ));
    }
    if claims.exp < Utc::now().timestamp() {
        return Err(OzoneError::ExpiredToken("JWT has expired".to_owned()));
    }
    let did = Did::parse(&claims.sub)
        .map_err(|_| OzoneError::InvalidToken(format!("invalid JWT sub DID '{}'", claims.sub)))?;
    if let Some(validator) = session_validator {
        validator(&did, claims.jti.as_deref(), claims.scope.as_deref())
            .map_err(OzoneError::InvalidToken)?;
    }
    let is_user_report = expected_lxm == Some("com.atproto.moderation.createReport");
    if !is_user_report && claims.scope.as_deref() != Some("com.atproto.access") {
        return Err(OzoneError::Forbidden(format!(
            "scope '{}' is not permitted for Ozone moderation/admin operations; full com.atproto.access required",
            claims.scope.as_deref().unwrap_or("<missing>")
        )));
    }
    Ok(did)
}

fn verify_basic_admin(encoded: &str, expected_password: &str) -> OzoneResult<()> {
    let decoded = B64_STD
        .decode(encoded)
        .map_err(|_| OzoneError::InvalidToken("invalid Basic auth base64".to_owned()))?;
    let creds = String::from_utf8(decoded)
        .map_err(|_| OzoneError::InvalidToken("Basic auth credentials must be UTF-8".to_owned()))?;
    let Some((user, pass)) = creds.split_once(':') else {
        return Err(OzoneError::InvalidToken(
            "malformed Basic auth credentials".to_owned(),
        ));
    };
    let user_ok = user.as_bytes().len() == b"admin".len()
        && bool::from(user.as_bytes().ct_eq(b"admin"));
    let pass_ok = pass.as_bytes().len() == expected_password.len()
        && bool::from(pass.as_bytes().ct_eq(expected_password.as_bytes()));
    if !(user_ok && pass_ok) {
        return Err(OzoneError::InvalidToken(
            "invalid Ozone admin credentials".to_owned(),
        ));
    }
    Ok(())
}

/// Requires that the caller is an active member of the Ozone moderation team.
pub fn require_team_member(caller: &OzoneCaller) -> OzoneResult<TeamRole> {
    caller.role.ok_or_else(|| {
        OzoneError::Forbidden(format!(
            "actor '{}' is not an active Ozone team member",
            caller.did
        ))
    })
}

/// Requires `#roleAdmin` (or Basic admin credentials).
pub fn require_admin(caller: &OzoneCaller) -> OzoneResult<()> {
    if caller.is_basic_admin || caller.role == Some(TeamRole::RoleAdmin) {
        return Ok(());
    }
    Err(OzoneError::Forbidden(
        "this operation requires tools.ozone.team.defs#roleAdmin".to_owned(),
    ))
}

/// Enforces the strict 4-tier Ozone RBAC matrix for `tools.ozone.moderation.emitEvent`.
pub fn check_event_permission(role: TeamRole, event: &ModEvent) -> OzoneResult<()> {
    match role {
        TeamRole::RoleAdmin | TeamRole::RoleModerator => Ok(()),
        TeamRole::RoleTriage => match event {
            ModEvent::Escalate(_)
            | ModEvent::Comment(_)
            | ModEvent::Tag(_)
            | ModEvent::PriorityScore(_)
            | ModEvent::Report(_) => Ok(()),
            _ => Err(OzoneError::Forbidden(
                "tools.ozone.team.defs#roleTriage is not permitted to emit this moderation action"
                    .to_owned(),
            )),
        },
        TeamRole::RoleVerifier => match event {
            ModEvent::Comment(_) | ModEvent::Tag(_) | ModEvent::Acknowledge(_) => Ok(()),
            _ => Err(OzoneError::Forbidden(
                "tools.ozone.team.defs#roleVerifier is not permitted to emit this moderation action"
                    .to_owned(),
            )),
        },
    }
}
