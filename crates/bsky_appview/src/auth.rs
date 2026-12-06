//! Service Auth JWT (`ES256K`/`ES256`) and PDS HS256 access JWT authentication for `bsky_appview`.

use std::sync::Arc;

use atproto_core::crypto::VerifyingKey;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::error::PdsError;
use atproto_pds::jwt::{ServiceAuthPolicy, ServiceAuthRegistry};

use crate::error::{AppViewError, AppViewResult};

const APPVIEW_AUTH_POLICY: ServiceAuthPolicy<'static> = ServiceAuthPolicy {
    allowed_aud_fragments: &["bsky_appview", "bsky_notif"],
    require_full_access_scope: false,
    full_access_exempt_lxm: None,
};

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
    shared: ServiceAuthRegistry,
}

impl AppViewAuthRegistry {
    /// Creates an auth registry initialized with an optional HS256 JWT secret.
    pub fn new(jwt_secret: Option<Vec<u8>>) -> Self {
        Self {
            shared: ServiceAuthRegistry::new(jwt_secret, true),
        }
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.shared.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.shared.register_verifying_key(did, key);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.shared.set_jwt_secret(secret);
    }

    pub fn set_auth_resolver(&self, resolver: VerifyingKeyResolver) {
        self.shared.set_key_resolver(resolver);
    }

    pub fn set_bearer_hook(&self, hook: BearerAuthHook) {
        self.shared.set_bearer_hook(hook);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.shared.set_session_validator(validator);
    }

    /// Returns a registered DID document, if any (also used for outbound service discovery).
    pub fn get_did_document(&self, did: &Did) -> Option<DidDocument> {
        self.shared.get_did_document(did)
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
        let did = self
            .shared
            .verify_bearer_token(token, service_did, expected_lxm, APPVIEW_AUTH_POLICY)
            .map_err(|err| match err {
                PdsError::ExpiredToken(m) => AppViewError::ExpiredToken(m),
                PdsError::AuthRequired(m) => AppViewError::AuthRequired(m),
                PdsError::Forbidden(m) => AppViewError::Forbidden(m),
                PdsError::Internal(m) => AppViewError::Internal(m),
                other => AppViewError::InvalidToken(other.detail().to_owned()),
            })?;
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
}
