//! Service Auth JWT (`ES256K`/`ES256`) and local HS256 PDS access JWT authentication for `bsky_feedgen`.

use std::sync::Arc;

use atproto_core::crypto::VerifyingKey;
use atproto_core::syntax::{Did, DidDocument};
use atproto_pds::error::PdsError;
use atproto_pds::jwt::{ServiceAuthPolicy, ServiceAuthRegistry};

use crate::error::{FeedGenError, FeedGenResult};

const FEEDGEN_AUTH_POLICY: ServiceAuthPolicy<'static> = ServiceAuthPolicy {
    allowed_aud_fragments: &["bsky_fg"],
    require_full_access_scope: false,
    full_access_exempt_lxm: None,
};

/// Pluggable callback resolving an account DID to its `#atproto` [`VerifyingKey`].
pub type FeedGenKeyResolver = Arc<dyn Fn(&Did) -> Option<VerifyingKey> + Send + Sync>;

/// Pluggable callback validating HS256 session liveness `(did, jti, scope)` against PDS state.
pub type SessionValidator =
    Arc<dyn Fn(&Did, Option<&str>, Option<&str>) -> Result<(), String> + Send + Sync>;

/// Thread-safe registry of DID documents, verifying keys, and HS256 JWT secret.
#[derive(Clone, Default)]
pub struct FeedGenAuthRegistry {
    shared: ServiceAuthRegistry,
}

impl FeedGenAuthRegistry {
    pub fn new(jwt_secret: Option<Vec<u8>>, allow_dev_access_jwt: bool) -> Self {
        Self {
            shared: ServiceAuthRegistry::new(jwt_secret, allow_dev_access_jwt),
        }
    }

    pub fn register_did_document(&self, doc: DidDocument) {
        self.shared.register_did_document(doc);
    }

    pub fn register_verifying_key(&self, did: Did, key: VerifyingKey) {
        self.shared.register_verifying_key(did, key);
    }

    pub fn set_key_resolver(&self, resolver: FeedGenKeyResolver) {
        self.shared.set_key_resolver(resolver);
    }

    pub fn set_jwt_secret(&self, secret: Vec<u8>) {
        self.shared.set_jwt_secret(secret);
    }

    pub fn set_session_validator(&self, validator: SessionValidator) {
        self.shared.set_session_validator(validator);
    }

    /// Authenticates an optional `Authorization: Bearer <token>` header.
    ///
    /// - Missing header returns `Ok(None)`.
    /// - Present header MUST verify strictly; malformed, tampered, wrong-`aud`, wrong-`lxm`,
    ///   or expired tokens ALWAYS return `Err(401)` (never silently ignored).
    pub fn authenticate_optional(
        &self,
        auth_header: Option<&str>,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> FeedGenResult<Option<Did>> {
        let Some(raw) = auth_header.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let token = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                FeedGenError::InvalidToken("Authorization header must use Bearer scheme".to_owned())
            })?;

        let did = self
            .shared
            .verify_bearer_token(token, service_did, expected_lxm, FEEDGEN_AUTH_POLICY)
            .map_err(|err| match err {
                PdsError::ExpiredToken(m) => FeedGenError::ExpiredToken(m),
                PdsError::AuthRequired(m) => FeedGenError::AuthRequired(m),
                PdsError::Internal(m) => FeedGenError::Internal(m),
                other => FeedGenError::InvalidToken(other.detail().to_owned()),
            })?;
        Ok(Some(did))
    }

    /// Authenticates a required `Authorization: Bearer <token>` header.
    pub fn authenticate_required(
        &self,
        auth_header: Option<&str>,
        service_did: &Did,
        expected_lxm: Option<&str>,
    ) -> FeedGenResult<Did> {
        self.authenticate_optional(auth_header, service_did, expected_lxm)?
            .ok_or_else(|| FeedGenError::AuthRequired("missing Authorization header".to_owned()))
    }
}
